//! What a Redblue *operation* means, in the one place both VMs read it.
//!
//! Two VMs now exist: the tree-walker in [`crate::Vm`], which is what `rb run`
//! uses and what the language is specified against, and the bytecode VM in
//! [`crate::bytecode::vm`], which runs a `.rbc`. They must agree on what
//! `1 + 2` is, what `xs[9]` says when `xs` holds one element, and what
//! `files.read` does — down to the wording of the failure.
//!
//! Rather than write that twice and keep the two copies in step by hand, every
//! operation both VMs need is here: the arithmetic and comparison operators,
//! indexing, property access, the builtin library, and the JSON and CSV
//! readers behind it. A VM decides *how* to reach an operation — by walking an
//! AST or by running an instruction — and this module says what it means.
//!
//! The tree-walker is the reference: what is here is what it already did,
//! moved rather than rewritten, so `rb run` behaves exactly as before.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use base64::Engine as _;
use chrono::format::{Item, StrftimeItems};
use chrono::{
    Datelike, FixedOffset, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone,
    Timelike,
};
use indexmap::IndexMap;
use sha2::{Digest, Sha256, Sha512};

use crate::error::{Error, LimitKind, Result, Span};
use crate::lexer::Lexer;
use crate::parser::{BinaryOp, Expr, Program, Statement, Stmt, UnaryOp};
use crate::value::{CapturedScope, Fields, Shared, Value, ValueKind, ValueKindOption};

/// Parses a module file into the program its top level declares.
///
/// The caller keeps the `Program` to remember that the module has already been
/// loaded, so a second `import` of the same name is a no-op rather than a second
/// binding of the same names. [`module_bindings_named`] reads the declarations out of
/// the same `Program`, so a module is read and parsed once however many names it
/// contributes.
///
/// Through [`crate::vfs`], not `std::fs`: on `wasm32-unknown-unknown` a module
/// is a file in the same in-memory filesystem `files.write` writes to, so a
/// program that writes a module and then imports it works. A `std::fs` read
/// would compile, pass every native test, and fail there.
pub fn module_program(path: &str, span: Span) -> Result<Program> {
    // An `import` reads a file on the program's behalf, so it needs the read
    // capability exactly as `files.read` does, and a refusal is reported at
    // the `import` that reached the file.
    crate::capability::check_read(path, span)?;
    let source = crate::vfs::read_to_string(path)
        .map_err(|e| Error::Io(format!("Cannot load module '{}': {}", path, e)))?;

    let tokens = Lexer::tokenize(&source)?;
    crate::parser::Parser::new(tokens).parse()
}

/// The snake_case spelling of a PascalCase module import name (`TodoCli` ->
/// `todo_cli`), or `None` when the name has no uppercase letter.
///
/// Used only as a fallback when the exact-case module path does not exist, so
/// an exact-case file always keeps precedence over its snake_case sibling.
pub(crate) fn snake_case_module_name(name: &str) -> Option<String> {
    let characters: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    let mut changed = false;
    for (index, character) in characters.iter().copied().enumerate() {
        if character.is_uppercase() {
            changed = true;
            if index > 0 {
                let previous = characters[index - 1];
                let next_is_lower = characters
                    .get(index + 1)
                    .is_some_and(|next| next.is_lowercase());
                let boundary = previous.is_lowercase()
                    || previous.is_numeric()
                    || (previous.is_uppercase() && next_is_lower);
                if boundary {
                    out.push('_');
                }
            }
            for lower in character.to_lowercase() {
                out.push(lower);
            }
        } else {
            out.push(character);
        }
    }
    if changed {
        Some(out)
    } else {
        None
    }
}

/// The relative paths an `import` of `name` is looked for, in the one order
/// every engine and the bundler uses.
///
/// The manifest's pinned path comes first, then the exact-case candidates under
/// `modules/` and `src/` for each source extension, then the extensionless
/// exact-case paths, and only after all of those the snake_case fallback files
/// for a PascalCase import. Keeping the whole list in one place is what makes
/// the tree-walker, the bytecode VM and the bundler select the same file when a
/// root-level exact-case file and a snake_case sibling both exist.
pub(crate) fn module_search_candidates(pinned: Option<&str>, name: &str) -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(pinned) = pinned {
        paths.push(pinned.to_string());
    }
    paths.extend([
        format!("modules/{name}.rbl"),
        format!("src/{name}.rbl"),
        format!("modules/{name}.redblue"),
        format!("src/{name}.redblue"),
        format!("modules/{name}.rb"),
        format!("src/{name}.rb"),
        format!("./modules/{name}"),
        name.to_string(),
    ]);
    if let Some(snake) = snake_case_module_name(name) {
        paths.extend([
            format!("modules/{snake}.rbl"),
            format!("src/{snake}.rbl"),
            format!("modules/{snake}.redblue"),
            format!("src/{snake}.redblue"),
            format!("modules/{snake}.rb"),
            format!("src/{snake}.rb"),
            format!("./modules/{snake}"),
            snake,
        ]);
    }
    paths
}

/// Whether a declaration called `declared` answers an import of `name`: the
/// exact spelling or a snake_case spelling in either direction.
///
/// Normalizing both names means a PascalCase import answers a snake_case
/// declaration (`import TodoCli` -> `module todo_cli`) and a snake_case import
/// answers a PascalCase declaration (`import todo_cli` -> `module TodoCli`).
fn module_name_matches(declared: &str, name: &str) -> bool {
    if declared == name {
        return true;
    }
    let declared_snake = snake_case_module_name(declared);
    let name_snake = snake_case_module_name(name);
    let declared_key = declared_snake.as_deref().unwrap_or(declared);
    let name_key = name_snake.as_deref().unwrap_or(name);
    declared_key == name_key
}

/// The declared module name in `program` that answers an import of `name`:
/// the exact spelling when the file declares it, otherwise a snake_case match.
///
/// The exact spelling wins even when a snake_case-matching declaration appears
/// earlier in the file: the two passes keep declaration order from deciding
/// between an exact match and a fallback match.
pub(crate) fn declared_module_name<'a>(program: &'a Program, name: &str) -> Option<&'a str> {
    let exact = program
        .statements
        .iter()
        .find_map(|stmt| match &stmt.statement {
            Statement::Module { name: declared, .. } if declared == name => Some(declared.as_str()),
            _ => None,
        });
    if exact.is_some() {
        return exact;
    }
    program
        .statements
        .iter()
        .find_map(|stmt| match &stmt.statement {
            Statement::Module { name: declared, .. } if module_name_matches(declared, name) => {
                Some(declared.as_str())
            }
            _ => None,
        })
}

/// The error for a multi-module file whose declarations none answer an import
/// of `name`, or `None` when the file declares no module, a single module, or
/// one that matches.
///
/// Shared by both engines and the bundler so a file declaring `module a` and
/// `module b` is refused consistently when it is imported as `c`. A file with
/// a single module declaration keeps the historical behavior of loading that
/// sole declaration regardless of its name, which existing modules rely on.
pub(crate) fn module_declaration_error(program: &Program, name: &str) -> Option<String> {
    let mut declarations = program
        .statements
        .iter()
        .filter_map(|stmt| match &stmt.statement {
            Statement::Module { name: declared, .. } => Some(declared.as_str()),
            _ => None,
        });
    let first_declared = declarations.next()?;
    let _second = declarations.next()?;
    if declared_module_name(program, name).is_some() {
        return None;
    }
    Some(format!(
        "Module file for '{name}' declares module '{first_declared}', so it cannot be imported as '{name}'"
    ))
}

/// The body of the module an import of `name` selects from `program`.
///
/// A PascalCase import whose file declares the snake_case spelling selects that
/// declaration, including when the file declares several sibling modules. With
/// no declaration matching either spelling this falls back to
/// [`crate::parser::module_body`].
pub fn module_body_for<'a>(program: &'a Program, name: &str) -> &'a [Stmt] {
    let declared = declared_module_name(program, name).unwrap_or(name);
    crate::parser::module_body_named(program, declared)
}

/// What running a module's declarations does to the importing program.
///
/// Evaluation and binding are separate operations so the caller keeps its own
/// name resolution: [`module_bindings_named`] evaluates each declaration and hands
/// the result to [`ModuleLoader::bind`], which refuses a second binding of a
/// constant exactly as the importing program's own `constant` would.
///
/// Binding before evaluating the next declaration is what lets a module's later
/// statement read a name an earlier statement bound. A caller that must not
/// keep a partial module after a failure is responsible for rolling back the
/// bindings it accepted; see [`crate::interpreter::Vm::load_module`].
pub trait ModuleLoader {
    /// Evaluates one of the module's expressions in the importing program's
    /// environment.
    fn evaluate(&mut self, expression: &Expr) -> Result<Value>;

    /// Reports whether this loader would refuse a write of this name, without
    /// writing anything.
    ///
    /// [`module_bindings_named`] calls this for every target of a multiple assignment
    /// before it binds any of them. That is what makes the statement atomic for
    /// the loader by itself, not only when its caller happens to snapshot and
    /// roll back the tables around the whole module.
    fn check_bind(&self, name: &str, is_constant: bool) -> Result<()>;

    /// Binds one name a single module declaration contributes.
    ///
    /// This can refuse, so its caller rolls the declaration back. A multiple
    /// assignment's targets use [`ModuleLoader::bind_checked`] after every one
    /// of them has passed `check_bind` instead.
    fn bind(&mut self, name: &str, value: Value, is_constant: bool) -> Result<()>;

    /// Binds one target of a multiple assignment whose targets have all passed
    /// [`ModuleLoader::check_bind`].
    ///
    /// Infallible by signature: a loader that would refuse the write says so in
    /// `check_bind`, so after the whole run has been checked there is no way
    /// for a later target to fail part-way through the writes.
    fn bind_checked(&mut self, name: &str, value: Value);

    /// Binds a function declaration reached while the module's top-level
    /// statements run in source order.
    ///
    /// A loader that keeps the module's functions in the module's own scope
    /// overrides this so a top-level `set` or `constant` can call a helper
    /// declared before it. The default ignores function declarations, which is
    /// enough for loaders that only collect a module's variable bindings.
    fn declare_function(&mut self, _statement: &Stmt) -> Result<()> {
        Ok(())
    }
}

/// Binds the declarations of a parsed module into `loader`, in source order.
///
/// Takes the parsed program rather than the path so that the file is read once:
/// reading it again could fail — the file could have gone away between the two
/// reads — after the caller had already installed some of the bindings.
///
/// Each declaration is evaluated and then bound before the next one is read, so
/// a module may read a name an earlier declaration of the same module bound. A
/// multiple assignment still evaluates all of its right-hand sides before
/// binding any of its names, then checks every target with
/// [`ModuleLoader::check_bind`] before writing any of them through
/// [`ModuleLoader::bind_checked`], which cannot fail. A refusal therefore
/// leaves the loader unchanged, and the loader is atomic by itself rather than
/// only when its caller rolls the whole module back.
/// Binds a module file's declarations into `loader`; when the file declares
/// several modules, `name` selects the declaration matching the imported name.
pub fn module_bindings_named(
    program: &Program,
    name: Option<&str>,
    loader: &mut impl ModuleLoader,
) -> Result<()> {
    let body = match name {
        Some(name) => module_body_for(program, name),
        None => crate::parser::module_body(program),
    };
    for stmt in body {
        // Each declaration is bound as it is read, not collected and bound at
        // the end: a module may read a name an earlier declaration of the same
        // module bound, exactly as those statements would read it inline, and a
        // top-level declaration can call a function declared before it. A
        // multiple assignment still evaluates all of its right-hand sides before
        // checking or binding any of its names. The check runs in the same
        // reverse order both VMs store, so a constant among the targets is
        // refused before any target is written and the two engines name the same
        // target.
        match &stmt.statement {
            Statement::Set { name, value } => {
                let value = loader.evaluate(value)?;
                loader.bind(name, value, false)?;
            }
            Statement::Constant { name, value } => {
                let value = loader.evaluate(value)?;
                loader.bind(name, value, true)?;
            }
            Statement::SetMultiple { names, values } => {
                let mut evaluated = Vec::with_capacity(values.len());
                for value in values {
                    evaluated.push(loader.evaluate(value)?);
                }
                for name in names.iter().rev() {
                    loader.check_bind(name, false)?;
                }
                for (name, value) in names.iter().zip(evaluated).rev() {
                    loader.bind_checked(name, value);
                }
            }
            Statement::Function { .. } | Statement::AsyncFunction { .. } => {
                loader.declare_function(stmt)?;
            }
            _ => continue,
        }
    }

    Ok(())
}

#[cfg(test)]
mod module_binding_order_tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct RecordingLoader {
        checks: RefCell<Vec<(String, bool)>>,
        attempts: Vec<(String, bool)>,
        refuse_bind: bool,
        allow_a: bool,
    }

    impl ModuleLoader for RecordingLoader {
        fn evaluate(&mut self, _expression: &Expr) -> Result<Value> {
            Ok(Value::Nothing())
        }

        fn check_bind(&self, name: &str, is_constant: bool) -> Result<()> {
            self.checks
                .borrow_mut()
                .push((name.to_string(), is_constant));
            if !self.allow_a && name == "a" {
                return Err(Error::Runtime(
                    "Cannot assign to constant 'a'".to_string(),
                    Span::unknown(),
                ));
            }
            Ok(())
        }

        fn bind(&mut self, name: &str, _value: Value, is_constant: bool) -> Result<()> {
            if self.refuse_bind {
                return Err(Error::Runtime(
                    "a single declaration bind must not run here".to_string(),
                    Span::unknown(),
                ));
            }
            self.attempts.push((name.to_string(), is_constant));
            Ok(())
        }

        fn bind_checked(&mut self, name: &str, _value: Value) {
            self.attempts.push((name.to_string(), false));
        }
    }

    /// A multiple assignment in a module checks its targets in the VMs' reverse
    /// store order, and checks all of them before binding any, so a constant
    /// among them is refused without a partial binding.
    #[test]
    fn edge_module_bindings_try_a_multiple_assignments_targets_in_reverse() {
        let tokens = Lexer::tokenize("set a, b to 1, 2\nconstant c to 3\n")
            .expect("the module source should lex");
        let program = crate::parser::Parser::new(tokens)
            .parse()
            .expect("the module source should parse");

        let mut loader = RecordingLoader::default();
        let error = module_bindings_named(&program, None, &mut loader)
            .expect_err("the loader refuses the constant target `a`");

        assert!(matches!(error, Error::Runtime(_, _)));
        assert_eq!(
            loader.checks.borrow().as_slice(),
            &[("b".to_string(), false), ("a".to_string(), false)],
            "the loader should check `b` before the refused `a`"
        );
        assert_eq!(
            loader.attempts,
            Vec::<(String, bool)>::new(),
            "a refused target must leave the loader with nothing bound"
        );
    }

    /// Once every target of a multiple assignment has passed `check_bind`, the
    /// writes go through `bind_checked`, which cannot fail. A loader whose
    /// single-declaration `bind` refuses therefore still completes the checked
    /// run: no earlier target is left bound by a later target's failure.
    #[test]
    fn edge_a_checked_multiple_assignment_uses_the_infallible_bind() {
        let tokens = Lexer::tokenize("set a, b to 1, 2\n").expect("the module source should lex");
        let program = crate::parser::Parser::new(tokens)
            .parse()
            .expect("the module source should parse");

        let mut loader = RecordingLoader {
            refuse_bind: true,
            allow_a: true,
            ..RecordingLoader::default()
        };
        module_bindings_named(&program, None, &mut loader)
            .expect("checked targets should bind without the fallible `bind`");

        assert_eq!(
            loader.attempts,
            vec![("b".to_string(), false), ("a".to_string(), false)],
            "both checked targets should be written, in the VMs' reverse store order"
        );
    }
}

/// `object.property`, and the failure for a receiver that is not a record.
pub fn property(span: Span, object: Value, name: &str) -> Result<Value> {
    if crate::matrix::is_matrix_value(&object) {
        if let Some(value) = crate::matrix::property(span, &object, name)? {
            return Ok(value);
        }
    }
    object.with_kind(|kind| match kind {
        ValueKind::Record(fields) => Ok(fields.get(name).cloned().unwrap_or(Value::Nothing())),
        ValueKind::Object(object)
            if crate::path::object_text(&object.name, &object.fields).is_some()
                || crate::matrix::is_matrix(&object.name, &object.fields) =>
        {
            Ok(object.fields.get(name).cloned().unwrap_or(Value::Nothing()))
        }
        ValueKind::Date(date) => Ok(date_property(**date, name)),
        ValueKind::Duration(duration) => Ok(duration_property(**duration, name)),
        _ => Err(Error::Runtime(
            "Cannot access property on non-object".to_string(),
            span,
        )),
    })
}

/// The zero-argument `close` function a `using` resource provides.
///
/// A `using` resource is a record, or an `object` value whose `has` fields
/// include `close`, holding a function (or builtin) under that field; a missing
/// or non-callable field is refused by name rather than surfacing later as a
/// call to an unknown hidden binding. An `object` method named `close` is
/// deliberately outside this field protocol: methods live on the type rather
/// than in the value's fields, and a resource declares `has close default ...`
/// (or uses a record) to be closed.
pub fn resource_close(span: Span, resource: &Value) -> Result<Value> {
    let close = property(span, resource.clone(), "close")?;
    match close.kind_ref() {
        Some(ValueKind::Function(_) | ValueKind::Builtin(_)) => Ok(close),
        _ => Err(Error::Runtime(
            "Resource has no 'close' function".to_string(),
            span,
        )),
    }
}

/// One named component of a date, or `nothing` for a name it does not have.
///
/// A missing property answers `nothing` for the same reason a record does: a
/// program can test for it, and a typo is a value it can see rather than an
/// error that stops the run.
fn date_property(date: NaiveDateTime, name: &str) -> Value {
    let number = match name {
        "year" => date.year() as f64,
        "month" => date.month() as f64,
        "day" => date.day() as f64,
        "hour" => date.hour() as f64,
        "minute" => date.minute() as f64,
        "second" => date.second() as f64,
        "weekday" => date.weekday().number_from_monday() as f64,
        "nanosecond" => date.nanosecond() as f64,
        _ => return Value::Nothing(),
    };
    Value::Number(number)
}

/// One named component of a duration, or `nothing` for a name it does not have.
///
/// `days`, `hours`, `minutes` and `seconds` are the components a reader sees:
/// the hours are the remainder inside the last day, and so on, so
/// `time.duration(90000)` reads as `1 day, 1 hour`. `total_seconds` is the whole
/// span, and `nanoseconds` is the fractional second that is left.
fn duration_property(duration: TimeDelta, name: &str) -> Value {
    let number = match name {
        "days" => duration.num_days() as f64,
        "hours" => (duration.num_hours() % 24) as f64,
        "minutes" => (duration.num_minutes() % 60) as f64,
        "seconds" => (duration.num_seconds() % 60) as f64,
        "total_seconds" => duration.as_seconds_f64(),
        // `subsec_nanos` is already signed: it is the fractional second with
        // the span's sign, so negating a negative span here turned -0.5
        // seconds into a positive half second that no longer summed to the
        // total.
        "nanoseconds" => duration.subsec_nanos() as f64,
        _ => return Value::Nothing(),
    };
    Value::Number(number)
}

/// `list[index]`, and every failure a bad index is.
pub fn index(span: Span, list: Value, index_value: Value) -> Result<Value> {
    if crate::matrix::is_matrix_value(&list) {
        return crate::matrix::index_row(span, &list, &index_value);
    }
    let Some(items) = list.as_list() else {
        return Err(Error::Runtime("Cannot index non-list".to_string(), span));
    };
    let Some(n) = index_value.as_number() else {
        return Err(Error::Runtime("Index must be a number".to_string(), span));
    };
    // A fractional index names no element, so it is rejected rather than
    // truncated: `items[0.5]` must not quietly answer `items[0]`.
    if n.fract() != 0.0 {
        return Err(Error::Runtime(
            format!(
                "Index {} is out of bounds: a list index must be a whole number",
                Value::Number(n)
            ),
            span,
        ));
    }
    // A negative index counts from the end, so `n as i64` saturates to
    // `i64::MIN` at one extreme. That sum is in range while `len` is
    // non-negative, but the bound is arithmetic rather than a stated
    // invariant, so it is checked instead of assumed, and the result is
    // converted rather than cast: a negative offset cast to `usize` wraps to a
    // huge value and would name a different element than the program asked for.
    let element = if n < 0.0 {
        (items.len() as i64).checked_add(n as i64)
    } else {
        Some(n as i64)
    }
    .and_then(|offset| usize::try_from(offset).ok())
    .and_then(|offset| items.value_at(offset));
    element.ok_or_else(|| {
        Error::Runtime(
            format!(
                "Index {} is out of bounds: length is {}, {}",
                Value::Number(n),
                items.len(),
                if items.is_empty() {
                    "the list is empty, so it has no valid index".to_string()
                } else {
                    format!("valid indexes are 0 to {}", items.len() - 1)
                }
            ),
            span,
        )
    })
}

/// The value of a binary operator, and the failure for the wrong types.
pub fn binary_op(span: Span, op: &BinaryOp, left: Value, right: Value) -> Result<Value> {
    // Inline scalars are the overwhelming majority of operands. Handle the
    // numeric cases (and text concatenation) before materializing owned
    // `ValueKind` snapshots, so shared heap payloads are never cloned just to
    // be inspected.
    if let (Some(a), Some(b)) = (left.as_number(), right.as_number()) {
        match op {
            BinaryOp::Add => return Value::number(a + b, span),
            BinaryOp::Sub => return Value::number(a - b, span),
            BinaryOp::Mul => return Value::number(a * b, span),
            BinaryOp::Div => {
                return if b == 0.0 {
                    Err(Error::Runtime("Division by zero".to_string(), span))
                } else {
                    Value::number(a / b, span)
                };
            }
            BinaryOp::Mod => {
                return if b == 0.0 {
                    Err(Error::Runtime("Modulo by zero".to_string(), span))
                } else {
                    Value::number(a % b, span)
                };
            }
            BinaryOp::Equal => return Ok(Value::YesNo(a == b)),
            BinaryOp::NotEqual => return Ok(Value::YesNo(a != b)),
            BinaryOp::Less | BinaryOp::LessEqual | BinaryOp::Greater | BinaryOp::GreaterEqual => {
                let Some(ordering) = a.partial_cmp(&b) else {
                    return Err(Error::Runtime(
                        "Cannot compare these numbers".to_string(),
                        span,
                    ));
                };
                let answer = match op {
                    BinaryOp::Less => ordering == std::cmp::Ordering::Less,
                    BinaryOp::LessEqual => ordering != std::cmp::Ordering::Greater,
                    BinaryOp::Greater => ordering == std::cmp::Ordering::Greater,
                    BinaryOp::GreaterEqual => ordering != std::cmp::Ordering::Less,
                    _ => unreachable!("matched a numeric comparison above"),
                };
                return Ok(Value::YesNo(answer));
            }
            _ => {}
        }
    }
    if matches!(op, BinaryOp::Add) && left.as_text().is_some() && right.as_text().is_some() {
        let mut left = left;
        if left.try_concat_text(&right) {
            return Ok(left);
        }
        let a = left.as_text().expect("checked text above");
        let b = right.as_text().expect("checked text above");
        return Ok(Value::Text(crate::value::SmallString::concat(a, b)));
    }
    match op {
        BinaryOp::Add => match ((left).into_kind(), (right).into_kind()) {
            (ValueKind::Number(a), ValueKind::Number(b)) => Value::number(a + b, span),
            (ValueKind::BigInt(a), ValueKind::BigInt(b)) => bigint_limited(span, a.add(&b)),
            (ValueKind::BigInt(a), ValueKind::Number(b)) => {
                let promoted = promote_number_to_bigint(span, "add", b)?;
                bigint_limited(span, a.add(&promoted))
            }
            (ValueKind::Number(a), ValueKind::BigInt(b)) => {
                let promoted = promote_number_to_bigint(span, "add", a)?;
                bigint_limited(span, promoted.add(&b))
            }
            (ValueKind::BigInt(_), other) => {
                Err(bigint_mixed(span, "add", "bigint", other.type_name()))
            }
            (other, ValueKind::BigInt(_)) => {
                Err(bigint_mixed(span, "add", other.type_name(), "bigint"))
            }
            (ValueKind::Decimal(a), ValueKind::Decimal(b)) => a
                .sum_with(*b)
                .map(|d| Value::Decimal(Box::new(d)))
                .map_err(|message| Error::Runtime(message, span)),
            (ValueKind::Decimal(_), other) => {
                Err(decimal_mixed(span, "add", "a decimal", other.type_name()))
            }
            (other, ValueKind::Decimal(_)) => {
                Err(decimal_mixed(span, "add", other.type_name(), "a decimal"))
            }
            (ValueKind::Text(a), ValueKind::Text(b)) => Ok(Value::Text(
                crate::value::SmallString::concat(a.as_str(), b.as_str()),
            )),
            (ValueKind::Date(date), ValueKind::Duration(delta)) => date_add(span, *date, *delta),
            (ValueKind::Duration(delta), ValueKind::Date(date)) => date_add(span, *date, *delta),
            (ValueKind::Duration(a), ValueKind::Duration(b)) => a
                .checked_add(&b)
                .map(|d| Value::Duration(Box::new(d)))
                .ok_or_else(|| Error::Runtime("The duration is too large".to_string(), span)),
            (ValueKind::Date(_), ValueKind::Date(_)) => Err(Error::Runtime(
                "Cannot add two dates; add a duration to a date".to_string(),
                span,
            )),
            _ => Err(Error::Runtime("Cannot add non-numbers".to_string(), span)),
        },
        BinaryOp::Sub => match ((left).into_kind(), (right).into_kind()) {
            (ValueKind::Number(a), ValueKind::Number(b)) => Value::number(a - b, span),
            (ValueKind::BigInt(a), ValueKind::BigInt(b)) => bigint_limited(span, a.sub(&b)),
            (ValueKind::BigInt(a), ValueKind::Number(b)) => {
                let promoted = promote_number_to_bigint(span, "subtract", b)?;
                bigint_limited(span, a.sub(&promoted))
            }
            (ValueKind::Number(a), ValueKind::BigInt(b)) => {
                let promoted = promote_number_to_bigint(span, "subtract", a)?;
                bigint_limited(span, promoted.sub(&b))
            }
            (ValueKind::BigInt(_), other) => {
                Err(bigint_mixed(span, "subtract", "bigint", other.type_name()))
            }
            (other, ValueKind::BigInt(_)) => {
                Err(bigint_mixed(span, "subtract", other.type_name(), "bigint"))
            }
            (ValueKind::Decimal(a), ValueKind::Decimal(b)) => a
                .difference(*b)
                .map(|d| Value::Decimal(Box::new(d)))
                .map_err(|message| Error::Runtime(message, span)),
            (ValueKind::Decimal(_), other) => Err(decimal_mixed(
                span,
                "subtract",
                "a decimal",
                other.type_name(),
            )),
            (other, ValueKind::Decimal(_)) => Err(decimal_mixed(
                span,
                "subtract",
                other.type_name(),
                "a decimal",
            )),
            (ValueKind::Date(a), ValueKind::Date(b)) => Ok(Value::Duration(Box::new(*a - *b))),
            (ValueKind::Date(date), ValueKind::Duration(delta)) => date_sub(span, *date, *delta),
            (ValueKind::Duration(a), ValueKind::Duration(b)) => a
                .checked_sub(&b)
                .map(|d| Value::Duration(Box::new(d)))
                .ok_or_else(|| Error::Runtime("The duration is too large".to_string(), span)),
            (ValueKind::Duration(_), ValueKind::Date(_)) => Err(Error::Runtime(
                "Cannot subtract a date from a duration".to_string(),
                span,
            )),
            _ => Err(Error::Runtime(
                "Cannot subtract non-numbers".to_string(),
                span,
            )),
        },
        BinaryOp::Mul => match ((left).into_kind(), (right).into_kind()) {
            (ValueKind::Number(a), ValueKind::Number(b)) => Value::number(a * b, span),
            (ValueKind::BigInt(a), ValueKind::BigInt(b)) => bigint_limited(span, a.mul(&b)),
            (ValueKind::BigInt(a), ValueKind::Number(b)) => {
                let promoted = promote_number_to_bigint(span, "multiply", b)?;
                bigint_limited(span, a.mul(&promoted))
            }
            (ValueKind::Number(a), ValueKind::BigInt(b)) => {
                let promoted = promote_number_to_bigint(span, "multiply", a)?;
                bigint_limited(span, promoted.mul(&b))
            }
            (ValueKind::BigInt(_), other) => {
                Err(bigint_mixed(span, "multiply", "bigint", other.type_name()))
            }
            (other, ValueKind::BigInt(_)) => {
                Err(bigint_mixed(span, "multiply", other.type_name(), "bigint"))
            }
            (ValueKind::Decimal(a), ValueKind::Decimal(b)) => a
                .product(*b)
                .map(|d| Value::Decimal(Box::new(d)))
                .map_err(|message| Error::Runtime(message, span)),
            (ValueKind::Decimal(_), other) => Err(decimal_mixed(
                span,
                "multiply",
                "a decimal",
                other.type_name(),
            )),
            (other, ValueKind::Decimal(_)) => Err(decimal_mixed(
                span,
                "multiply",
                other.type_name(),
                "a decimal",
            )),
            _ => Err(Error::Runtime(
                "Cannot multiply non-numbers".to_string(),
                span,
            )),
        },
        BinaryOp::Div => match ((left).into_kind(), (right).into_kind()) {
            (ValueKind::Number(a), ValueKind::Number(b)) => {
                if b == 0.0 {
                    Err(Error::Runtime("Division by zero".to_string(), span))
                } else {
                    Value::number(a / b, span)
                }
            }
            (ValueKind::BigInt(a), ValueKind::BigInt(b)) => a
                .quotient(&b)
                .map(|q| Value::BigInt(Box::new(q)))
                .map_err(|message| Error::Runtime(message, span)),
            (ValueKind::BigInt(a), ValueKind::Number(b)) => {
                let promoted = promote_number_to_bigint(span, "divide", b)?;
                a.quotient(&promoted)
                    .map(|q| Value::BigInt(Box::new(q)))
                    .map_err(|message| Error::Runtime(message, span))
            }
            (ValueKind::Number(a), ValueKind::BigInt(b)) => {
                let promoted = promote_number_to_bigint(span, "divide", a)?;
                promoted
                    .quotient(&b)
                    .map(|q| Value::BigInt(Box::new(q)))
                    .map_err(|message| Error::Runtime(message, span))
            }
            (ValueKind::BigInt(_), other) => {
                Err(bigint_mixed(span, "divide", "bigint", other.type_name()))
            }
            (other, ValueKind::BigInt(_)) => {
                Err(bigint_mixed(span, "divide", other.type_name(), "bigint"))
            }
            (ValueKind::Decimal(a), ValueKind::Decimal(b)) => a
                .quotient(*b)
                .map(|d| Value::Decimal(Box::new(d)))
                .map_err(|message| Error::Runtime(message, span)),
            (ValueKind::Decimal(_), other) => Err(decimal_mixed(
                span,
                "divide",
                "a decimal",
                other.type_name(),
            )),
            (other, ValueKind::Decimal(_)) => Err(decimal_mixed(
                span,
                "divide",
                other.type_name(),
                "a decimal",
            )),
            _ => Err(Error::Runtime(
                "Cannot divide non-numbers".to_string(),
                span,
            )),
        },
        BinaryOp::Mod => match ((left).into_kind(), (right).into_kind()) {
            (ValueKind::Number(a), ValueKind::Number(b)) => {
                if b == 0.0 {
                    Err(Error::Runtime("Modulo by zero".to_string(), span))
                } else {
                    Value::number(a % b, span)
                }
            }
            (ValueKind::BigInt(a), ValueKind::BigInt(b)) => a
                .remainder(&b)
                .map(|r| Value::BigInt(Box::new(r)))
                .map_err(|message| Error::Runtime(message, span)),
            (ValueKind::BigInt(a), ValueKind::Number(b)) => {
                let promoted = promote_number_to_bigint(span, "modulo", b)?;
                a.remainder(&promoted)
                    .map(|r| Value::BigInt(Box::new(r)))
                    .map_err(|message| Error::Runtime(message, span))
            }
            (ValueKind::Number(a), ValueKind::BigInt(b)) => {
                let promoted = promote_number_to_bigint(span, "modulo", a)?;
                promoted
                    .remainder(&b)
                    .map(|r| Value::BigInt(Box::new(r)))
                    .map_err(|message| Error::Runtime(message, span))
            }
            (ValueKind::BigInt(_), other) => {
                Err(bigint_mixed(span, "modulo", "bigint", other.type_name()))
            }
            (other, ValueKind::BigInt(_)) => {
                Err(bigint_mixed(span, "modulo", other.type_name(), "bigint"))
            }
            (ValueKind::Decimal(a), ValueKind::Decimal(b)) => a
                .remainder(*b)
                .map(|d| Value::Decimal(Box::new(d)))
                .map_err(|message| Error::Runtime(message, span)),
            (ValueKind::Decimal(_), other) => Err(decimal_mixed(
                span,
                "modulo",
                "a decimal",
                other.type_name(),
            )),
            (other, ValueKind::Decimal(_)) => Err(decimal_mixed(
                span,
                "modulo",
                other.type_name(),
                "a decimal",
            )),
            _ => Err(Error::Runtime(
                "Cannot modulo non-numbers".to_string(),
                span,
            )),
        },
        BinaryOp::Equal => equality(span, left, right, false),
        BinaryOp::NotEqual => equality(span, left, right, true),
        BinaryOp::Less => compare(span, op, left, right),
        BinaryOp::LessEqual => compare(span, op, left, right),
        BinaryOp::Greater => compare(span, op, left, right),
        BinaryOp::GreaterEqual => compare(span, op, left, right),
        BinaryOp::And => Ok(Value::YesNo(left.is_truthy() && right.is_truthy())),
        BinaryOp::Or => Ok(Value::YesNo(left.is_truthy() || right.is_truthy())),
        BinaryOp::In => {
            if let Some(items) = right.as_list() {
                for item in items.iter() {
                    if membership(span, &left, item)? {
                        return Ok(Value::YesNo(true));
                    }
                }
                Ok(Value::YesNo(false))
            } else {
                Err(Error::Runtime(
                    "Right side of 'in' must be a list".to_string(),
                    span,
                ))
            }
        }
    }
}

/// Wraps a checked `BigInt` result, reporting a magnitude-cap refusal as the
/// host's resource limit rather than a program type error.
fn bigint_limited(
    span: Span,
    result: std::result::Result<crate::bigint::BigInt, String>,
) -> Result<Value> {
    result
        .map(|value| Value::BigInt(Box::new(value)))
        .map_err(|message| {
            if message == crate::bigint::TOO_LARGE {
                Error::Limit(LimitKind::BigInt, message, span)
            } else {
                Error::Runtime(message, span)
            }
        })
}

/// Promotes a whole finite `number` to a `BigInt` for mixed arithmetic,
/// refusing a fraction or a non-finite value explicitly.
fn promote_number_to_bigint(
    span: Span,
    operation: &str,
    number: f64,
) -> Result<crate::bigint::BigInt> {
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(Error::Runtime(
            format!(
                "Cannot {operation} a bigint with {number}: only whole numbers promote; \
                 convert explicitly with bigint.from_text"
            ),
            span,
        ));
    }
    crate::bigint::BigInt::from_f64(number).map_err(|message| Error::Runtime(message, span))
}

/// The refusal a binary operation gives when one side is a bigint and the other
/// is a kind that has no exact integer value to promote.
fn bigint_mixed(span: Span, operation: &str, left: &str, right: &str) -> Error {
    let with_article = |kind: &str| {
        if kind.starts_with("a ") || kind.starts_with("an ") {
            kind.to_string()
        } else {
            format!("a {kind}")
        }
    };
    Error::Runtime(
        format!(
            "Cannot {operation} {} with {}; convert explicitly with bigint.from_text or \
             bigint.to_text",
            with_article(left),
            with_article(right)
        ),
        span,
    )
}

/// Compares a `BigInt` with a finite `f64` exactly, without converting the
/// bigint to an `f64`.
pub(crate) fn compare_bigint_number(
    big: &crate::bigint::BigInt,
    number: f64,
) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    if number.is_nan() {
        return None;
    }
    if number == f64::INFINITY {
        return Some(Ordering::Less);
    }
    if number == f64::NEG_INFINITY {
        return Some(Ordering::Greater);
    }
    let truncated = number.trunc();
    let whole = crate::bigint::BigInt::from_f64(truncated).ok()?;
    let fraction = number - truncated;
    match big.cmp(&whole) {
        Ordering::Less => Some(Ordering::Less),
        Ordering::Greater => Some(Ordering::Greater),
        Ordering::Equal => {
            if fraction > 0.0 {
                Some(Ordering::Less)
            } else if fraction < 0.0 {
                Some(Ordering::Greater)
            } else {
                Some(Ordering::Equal)
            }
        }
    }
}

/// The refusal a binary operator gives when one side is a decimal and the other
/// is not. The conversion is deliberately not implicit: `0.1` as a number is not
/// exactly one tenth, and quietly treating it as one would be the money bug the
/// decimal type exists to prevent.
fn decimal_mixed(span: Span, operation: &str, left: &str, right: &str) -> Error {
    fn with_article(kind: &str) -> String {
        if kind.starts_with("a ") || kind.starts_with("an ") {
            kind.to_string()
        } else {
            format!("a {kind}")
        }
    }
    Error::Runtime(
        format!(
            "Cannot {operation} {} with {}; convert explicitly with \
             decimal.from_number or decimal.to_number",
            with_article(left),
            with_article(right)
        ),
        span,
    )
}

/// `date + duration` and `duration + date`, refusing a span that leaves the
/// calendar.
fn date_add(span: Span, date: NaiveDateTime, delta: TimeDelta) -> Result<Value> {
    date.checked_add_signed(delta)
        .map(|d| Value::Date(Box::new(d)))
        .ok_or_else(|| {
            Error::Runtime(
                "The date is too far from the calendar this language can name".to_string(),
                span,
            )
        })
}

/// `date - duration`, refusing a span that leaves the calendar.
fn date_sub(span: Span, date: NaiveDateTime, delta: TimeDelta) -> Result<Value> {
    date.checked_sub_signed(delta)
        .map(|d| Value::Date(Box::new(d)))
        .ok_or_else(|| {
            Error::Runtime(
                "The date is too far from the calendar this language can name".to_string(),
                span,
            )
        })
}

/// `is` and `is not`, refusing a date, duration or decimal mixed with a number.
///
/// Ordering already treats the kinds as incomparable, and equality is the same
/// question: `date is 5` used to answer a silent `no`, which looks like a real
/// answer to a program that compared the wrong kinds. The refusal names both
/// kinds, exactly as ordering does, so a `try … catch error of Runtime` can
/// report it. It reaches through lists, records and objects, because a list
/// holding a decimal and one holding a number are just as mixed as their
/// elements, and answering `no` there would hide the same mistake.
fn equality(span: Span, left: Value, right: Value, negated: bool) -> Result<Value> {
    let mixed = find_mixed_kinds(&left, &right, direct_mixed_kinds)
        .map_err(|message| Error::Runtime(message.to_string(), span))?;
    if let Some((left_kind, right_kind)) = mixed {
        return Err(Error::Runtime(
            format!("Cannot compare a {left_kind} with a {right_kind}"),
            span,
        ));
    }
    let equal = left == right;
    Ok(Value::YesNo(if negated { !equal } else { equal }))
}

/// Whether `left` is one of the members, refusing only the decimal/number mix.
///
/// Membership asks whether a value equals an element, not whether the two are
/// comparable in every kind: `date in [5, date]` has a `yes` answer even though
/// `date is 5` is refused. The decimal/number mix is different because the
/// phase that added decimals made every operation between them explicit, so a
/// membership answer of `no` would hide a conversion the program did not write.
fn membership(span: Span, left: &Value, item: &Value) -> Result<bool> {
    let mixed = find_mixed_kinds(left, item, direct_decimal_mixed_kinds)
        .map_err(|message| Error::Runtime(message.to_string(), span))?;
    if let Some((left_kind, right_kind)) = mixed {
        return Err(Error::Runtime(
            format!("Cannot compare a {left_kind} with a {right_kind}"),
            span,
        ));
    }
    Ok(left == item)
}

fn direct_mixed_kinds(left: &Value, right: &Value) -> Option<(&'static str, &'static str)> {
    left.with_kind(|left_kind| {
        right.with_kind(|right_kind| match (left_kind, right_kind) {
            (ValueKind::Date(_), ValueKind::Number(_)) => Some(("date", "number")),
            (ValueKind::Number(_), ValueKind::Date(_)) => Some(("number", "date")),
            (ValueKind::Duration(_), ValueKind::Number(_)) => Some(("duration", "number")),
            (ValueKind::Number(_), ValueKind::Duration(_)) => Some(("number", "duration")),
            (ValueKind::Decimal(_), ValueKind::Number(_)) => Some(("decimal", "number")),
            (ValueKind::Number(_), ValueKind::Decimal(_)) => Some(("number", "decimal")),
            (ValueKind::BigInt(_), ValueKind::Decimal(_)) => Some(("bigint", "decimal")),
            (ValueKind::Decimal(_), ValueKind::BigInt(_)) => Some(("decimal", "bigint")),
            _ => None,
        })
    })
}

fn direct_decimal_mixed_kinds(left: &Value, right: &Value) -> Option<(&'static str, &'static str)> {
    left.with_kind(|left_kind| {
        right.with_kind(|right_kind| match (left_kind, right_kind) {
            (ValueKind::Decimal(_), ValueKind::Number(_)) => Some(("decimal", "number")),
            (ValueKind::Number(_), ValueKind::Decimal(_)) => Some(("number", "decimal")),
            _ => None,
        })
    })
}

/// The most candidate pairs one mixed-kind scan will examine for the unpaired
/// tail of two lists of different lengths.
///
/// The index-aligned prefix is linear in the shorter list and is queued
/// directly, and the unpaired tail collapses repeated scalar kinds to one
/// representative per kind, so a mismatch of ordinary scalar lists stays
/// linear. Tail containers are never collapsed because the recursive arm
/// descends into their fields, so every container in the tail is compared
/// against compatible containers of the other list. That cross product is
/// quadratic in time; the budget counts every candidate pair examined,
/// compatible or not, and reports a clean `Runtime` error past the limit
/// instead of spinning.
const MAX_MIXED_KIND_PAIRS: usize = 2_000_000;

/// The message reported when a mixed-kind scan exceeds its pair budget.
const MIXED_KIND_SCAN_LIMIT: &str =
    "Cannot compare these values: too many unpaired elements to scan for mixed kinds";

/// A tag naming a value's top-level kind.
///
/// Used to classify values in the unpaired part of a list scan: repeated
/// scalar kinds collapse because both mixed-kind checks depend on the
/// top-level kind alone.
fn mixed_kind_tag(value: &Value) -> u8 {
    value.with_kind(|kind| match kind {
        ValueKind::Nothing => 0,
        ValueKind::Number(_) => 1,
        ValueKind::Text(_) => 2,
        ValueKind::YesNo(_) => 3,
        ValueKind::List(_) => 4,
        ValueKind::Record(_) => 5,
        ValueKind::Object(_) => 6,
        ValueKind::Function(_) => 7,
        ValueKind::Builtin(_) => 8,
        ValueKind::Date(_) => 9,
        ValueKind::Duration(_) => 10,
        ValueKind::Decimal(_) => 11,
        ValueKind::BigInt(_) => 12,
        ValueKind::Weak(_) => 13,
    })
}

/// Whether a tag names a scalar, which the mixed-kind checks can compare
/// directly with another scalar.
fn is_scalar_tag(tag: u8) -> bool {
    matches!(tag, 0 | 1 | 2 | 3 | 8 | 9 | 10 | 11 | 12 | 13)
}

/// Queues one pair while accounting against the scan's pair budget.
fn push_mixed_pair<'a>(
    work: &mut Vec<(&'a Value, &'a Value)>,
    pair: (&'a Value, &'a Value),
    budget: &mut usize,
) -> std::result::Result<(), &'static str> {
    if *budget == 0 {
        return Err(MIXED_KIND_SCAN_LIMIT);
    }
    *budget -= 1;
    work.push(pair);
    Ok(())
}

/// Queues the comparisons between the unpaired tail of one list and the other
/// list, keeping repeated scalar scans linear.
///
/// The recursive walk paired every unpaired element with every element of the
/// other list, which is quadratic when one list is far longer than the other.
/// Only two families of those pairs can ever produce a result: scalar versus
/// scalar (the direct check depends only on the two kinds), and container
/// versus container of the same recursive family (`List`/`List`,
/// `Record`/`Record`, and `Object`/`Object` with the same name).
///
/// Repeated scalar kinds are collapsed to their first occurrence, preserving
/// the original left-to-right order, because the direct check keys only on the
/// top-level kinds. Containers are never collapsed: the recursive arm descends
/// into their fields, so two tail containers of the same kind can hold
/// different mixed-kind content and every one of them must be scanned against
/// the other list. The pair budget bounds that cross product.
fn queue_unpaired<'a>(
    tail_source: &'a [Value],
    common: usize,
    other: &'a [Value],
    tail_is_left: bool,
    work: &mut Vec<(&'a Value, &'a Value)>,
    budget: &mut usize,
) -> std::result::Result<(), &'static str> {
    let mut kept: Vec<&'a Value> = Vec::new();
    let mut seen_scalar = [false; 14];
    for item in &tail_source[common..] {
        let tag = mixed_kind_tag(item);
        if matches!(tag, 4..=6) {
            kept.push(item);
        } else if is_scalar_tag(tag) && !seen_scalar[tag as usize] {
            seen_scalar[tag as usize] = true;
            kept.push(item);
        }
    }
    let mut other_scalars: Vec<&'a Value> = Vec::new();
    let mut seen_other = [false; 14];
    for item in other {
        let tag = mixed_kind_tag(item);
        if is_scalar_tag(tag) && !seen_other[tag as usize] {
            seen_other[tag as usize] = true;
            other_scalars.push(item);
        }
    }

    let ordered = |item: &'a Value, mate: &'a Value| {
        if tail_is_left {
            (item, mate)
        } else {
            (mate, item)
        }
    };

    for item in kept.into_iter().rev() {
        match mixed_kind_tag(item) {
            tag @ 4..=6 => {
                for mate in other.iter().rev() {
                    if *budget == 0 {
                        return Err(MIXED_KIND_SCAN_LIMIT);
                    }
                    *budget -= 1;
                    let compatible = match (tag, item.kind_ref(), mate.kind_ref()) {
                        (4, Some(ValueKind::List(_)), Some(ValueKind::List(_))) => true,
                        (5, Some(ValueKind::Record(_)), Some(ValueKind::Record(_))) => true,
                        (6, Some(ValueKind::Object(item)), Some(ValueKind::Object(mate))) => {
                            item.name == mate.name
                        }
                        _ => false,
                    };
                    if compatible {
                        work.push(ordered(item, mate));
                    }
                }
            }
            _ => {
                for &mate in other_scalars.iter().rev() {
                    push_mixed_pair(work, ordered(item, mate), budget)?;
                }
            }
        }
    }
    Ok(())
}

/// The scan for a mixed pair below `left` and `right`, remembering the
/// container pairs it has already entered.
///
/// The walk is an explicit work list rather than recursion, so how deeply the
/// two values nest is bounded by heap rather than by the call stack. A host or
/// a program can build a deeply nested list (`set x to [x]` in a loop), and
/// `is`/`is in` must answer or refuse it rather than abort the process.
///
/// A host-built record (or object or list) can also reach itself through a
/// field, and without the visited pairs the walk would descend the same pair of
/// nodes forever. An already-entered pair has had all its children queued on
/// that first visit, so skipping it loses no mix and terminates. Children are
/// pushed in reverse so they are popped in the same left-to-right order the
/// recursive walk visited them, keeping the first reported kind pair stable.
///
/// Lists of different lengths queue their unpaired elements through
/// [`queue_unpaired`] and report a clean error once the pair budget is spent.
fn find_mixed_kinds<'a>(
    left: &'a Value,
    right: &'a Value,
    direct: fn(&Value, &Value) -> Option<(&'static str, &'static str)>,
) -> std::result::Result<Option<(&'static str, &'static str)>, &'static str> {
    let mut seen = HashSet::new();
    let mut work: Vec<(&Value, &Value)> = vec![(left, right)];
    let mut budget = MAX_MIXED_KIND_PAIRS;
    while let Some((left, right)) = work.pop() {
        if let Some(found) = direct(left, right) {
            return Ok(Some(found));
        }
        if let (Some(left_node), Some(right_node)) = (
            crate::value::value_node_identity(left),
            crate::value::value_node_identity(right),
        ) {
            if !seen.insert((left_node, right_node)) {
                continue;
            }
        }
        match (left.kind_ref(), right.kind_ref()) {
            (Some(ValueKind::List(a)), Some(ValueKind::List(b))) => {
                // A plain zip stops at the shorter list, so `[1, decimal] is
                // [1]` compared only the first elements and answered `no` even
                // though the decimal was mixed with the number on the other
                // side. Unpaired elements are still checked against the other
                // list, via the linear tail queue rather than every cross pair.
                let common = a.len().min(b.len());
                // The aligned prefix is linear in the shorter list and its
                // answer is fixed by the two kinds at each index, so it is
                // queued directly rather than charged against the cross-product
                // budget: equal-length lists of any size never refuse here.
                for index in (0..common).rev() {
                    work.push((&a[index], &b[index]));
                }
                if a.len() > common {
                    queue_unpaired(a, common, b, true, &mut work, &mut budget)?;
                }
                if b.len() > common {
                    queue_unpaired(b, common, a, false, &mut work, &mut budget)?;
                }
            }
            (Some(ValueKind::Record(a)), Some(ValueKind::Record(b))) => {
                for (name, value) in a.iter().rev() {
                    if let Some(other) = b.get(name) {
                        work.push((value, other));
                    }
                }
            }
            (Some(ValueKind::Object(a)), Some(ValueKind::Object(b))) if a.name == b.name => {
                for (name, value) in a.fields.iter().rev() {
                    if let Some(other) = b.fields.get(name) {
                        work.push((value, other));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// `<`, `<=`, `>` and `>=` over numbers, dates and durations.
///
/// A date and a number are different kinds of value, so ordering them is a
/// refusal rather than a coercion: a program that wrote `date < 5` asked a
/// question with no answer, and it is told which two kinds it mixed.
fn compare(span: Span, op: &BinaryOp, left: Value, right: Value) -> Result<Value> {
    use std::cmp::Ordering;

    let ordering = left.with_kind(|left_kind| {
        right.with_kind(|right_kind| -> Result<Option<Ordering>> {
            match (left_kind, right_kind) {
                (ValueKind::Number(a), ValueKind::Number(b)) => Ok(a.partial_cmp(b)),
                (ValueKind::BigInt(a), ValueKind::BigInt(b)) => Ok(Some(a.cmp(b))),
                (ValueKind::BigInt(a), ValueKind::Number(b)) => Ok(compare_bigint_number(a, *b)),
                (ValueKind::Number(a), ValueKind::BigInt(b)) => {
                    Ok(compare_bigint_number(b, *a).map(std::cmp::Ordering::reverse))
                }
                (ValueKind::Decimal(a), ValueKind::Decimal(b)) => Ok(Some(
                    a.compare((**b).clone())
                        .map_err(|message| Error::Runtime(message, span))?,
                )),
                (ValueKind::Date(a), ValueKind::Date(b)) => Ok(Some(a.cmp(b))),
                (ValueKind::Duration(a), ValueKind::Duration(b)) => Ok(Some(a.cmp(b))),
                (ValueKind::Date(_), other) => Err(Error::Runtime(
                    format!("Cannot compare a date with a {}", other.type_name()),
                    span,
                )),
                (other, ValueKind::Date(_)) => Err(Error::Runtime(
                    format!("Cannot compare a {} with a date", other.type_name()),
                    span,
                )),
                (ValueKind::Duration(_), other) => Err(Error::Runtime(
                    format!("Cannot compare a duration with a {}", other.type_name()),
                    span,
                )),
                (other, ValueKind::Duration(_)) => Err(Error::Runtime(
                    format!("Cannot compare a {} with a duration", other.type_name()),
                    span,
                )),
                (ValueKind::Decimal(_), other) => Err(Error::Runtime(
                    format!("Cannot compare a decimal with a {}", other.type_name()),
                    span,
                )),
                (other, ValueKind::Decimal(_)) => Err(Error::Runtime(
                    format!("Cannot compare a {} with a decimal", other.type_name()),
                    span,
                )),
                (ValueKind::BigInt(_), other) => Err(Error::Runtime(
                    format!("Cannot compare a bigint with a {}", other.type_name()),
                    span,
                )),
                (other, ValueKind::BigInt(_)) => Err(Error::Runtime(
                    format!("Cannot compare a {} with a bigint", other.type_name()),
                    span,
                )),
                _ => Err(Error::Runtime(
                    "Cannot compare non-numbers".to_string(),
                    span,
                )),
            }
        })
    })?;
    let ordering =
        ordering.ok_or_else(|| Error::Runtime("Cannot compare these numbers".to_string(), span))?;
    let answer = match op {
        BinaryOp::Less => ordering == Ordering::Less,
        BinaryOp::LessEqual => ordering != Ordering::Greater,
        BinaryOp::Greater => ordering == Ordering::Greater,
        BinaryOp::GreaterEqual => ordering != Ordering::Less,
        _ => {
            return Err(Error::Runtime(
                "Cannot compare these values".to_string(),
                span,
            ))
        }
    };
    Ok(Value::YesNo(answer))
}

/// The value of a unary operator, and the failure for the wrong type.
pub fn unary_op(span: Span, op: &UnaryOp, value: Value) -> Result<Value> {
    match op {
        UnaryOp::Neg => {
            if let Some(number) = value.as_number() {
                return Ok(Value::Number(-number));
            }
            match value.kind_ref() {
                Some(ValueKind::BigInt(big)) => Ok(Value::BigInt(Box::new(big.negated()))),
                Some(ValueKind::Decimal(decimal)) => decimal
                    .negated()
                    .map(|d| Value::Decimal(Box::new(d)))
                    .map_err(|message| Error::Runtime(message, span)),
                _ => Err(Error::Runtime("Cannot negate non-number".to_string(), span)),
            }
        }
        UnaryOp::Not => Ok(Value::YesNo(!value.is_truthy())),
    }
}

/// `append(name, value)` with the name lookup folded in: given the binding a
/// read of `name` resolves to, this grows it and returns.
///
/// `current` is `None` for a name no scope holds, and a `&mut` for one that is.
/// Taking the binding by reference rather than by value is the whole of what
/// makes the append a step: a value read *out* of a scope carries a second
/// handle on the storage, and `make_mut` answers a second handle with a copy.
/// Growing through the binding itself is the only way to see that the caller is
/// the one holding it.
///
/// A name that holds something other than a list is refused rather than bound
/// over: `append` grows a list, and replacing a number with a list would make it
/// a `set` that says nothing about what it did.
pub fn append_through(
    span: Span,
    name: &str,
    current: Option<&mut Value>,
    value: Value,
) -> Result<()> {
    let Some(list) = current else {
        return Err(Error::Runtime(
            format!("Cannot append to '{name}': no name '{name}' is bound to a list"),
            span,
        ));
    };
    if !list.append(value) {
        return Err(Error::Runtime(
            format!(
                "Cannot append to '{name}': it holds a {}, not a list",
                list.type_name()
            ),
            span,
        ));
    }
    Ok(())
}

/// The name `append` grows, and the refusal for a call that did not give one.
pub fn append_target(span: Span, args: &[Value]) -> Result<&str> {
    match (args.first().and_then(Value::kind_ref), args.len()) {
        (Some(ValueKind::Text(name)), 2) => Ok(name.as_str()),
        _ => Err(Error::Runtime(
            "append requires a name and a value, as in append(\"xs\", 1)".to_string(),
            span,
        )),
    }
}

/// How long `instant` is after the Unix epoch, to nanosecond precision.
///
/// `SystemTime::duration_since` is `Err` for any instant before
/// 1970-01-01T00:00:00Z, which is a clock set backwards, and `Err` must not be
/// an `unwrap`: an `unwrap` here unwinds the interpreter thread, so a Redblue
/// program that merely called `time.now()` would abort the process instead of
/// getting an error it could `catch`. The message names the clock rather than
/// the underlying `SystemTimeError`, whose text ("second time provided was
/// later than self") says nothing about what the program did.
///
/// The instant is a parameter rather than a `SystemTime::now()` call inside,
/// so the pre-epoch path is reachable from a test that passes the instant
/// directly. Without that seam the only way to exercise it is to set the
/// machine's clock, which no test may do.
fn since_epoch(instant: SystemTime, span: Span) -> Result<Duration> {
    instant.duration_since(UNIX_EPOCH).map_err(|_| {
        Error::Runtime(
            "The system clock is set before 1970-01-01T00:00:00Z, so time cannot be read from it"
                .to_string(),
            span,
        )
    })
}

/// The current instant, as the `time` module reads it.
///
/// `SystemTime::now()` panics on `wasm32-unknown-unknown` — that platform has
/// no clock for a program to read — and a panic there aborts the whole module
/// instance rather than failing one run, so a playground whose `time.now()`
/// took the page down with it would be worse than one that says no.
///
/// The playground asks the host for the time instead: `redblue.js` passes the
/// browser's `Date.now()` through `rb_set_clock` before each run, and a host
/// that does not is told so. This is a source of a value, like the filesystem
/// and the network: nothing about how `time` is *used* differs, and
/// `time.format`, `time.unix` and the arithmetic over a timestamp are the same
/// code in both builds.
#[cfg(not(target_arch = "wasm32"))]
fn now() -> Result<SystemTime> {
    Ok(SystemTime::now())
}

#[cfg(test)]
thread_local! {
    /// An instant a unit test injects for [`current_instant`].
    ///
    /// The native clock cannot be moved before 1970, and `rb_set_clock` is a
    /// playground export that is deliberately inert here. This is thread-local
    /// so it cannot bleed into a test running in parallel, and it exists only
    /// in the test build.
    static TEST_CLOCK: Cell<Option<SystemTime>> = const { Cell::new(None) };
}

/// Runs `body` with [`current_instant`] answering `instant`, then restores the
/// previous test clock however `body` ends.
#[cfg(test)]
pub(crate) fn with_test_clock<T>(instant: SystemTime, body: impl FnOnce() -> T) -> T {
    struct Restore(Option<SystemTime>);

    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_CLOCK.with(|slot| slot.set(self.0));
        }
    }

    let previous = TEST_CLOCK.with(|slot| slot.replace(Some(instant)));
    let _restore = Restore(previous);
    body()
}

/// The playground's clock, as a [`Duration`] from the Unix epoch. `None` until
/// the host has supplied one.
#[cfg(target_arch = "wasm32")]
static HOST_CLOCK: std::sync::Mutex<Option<Duration>> = std::sync::Mutex::new(None);

/// Records the host's clock. Exported as `rb_set_clock`; see [`now`].
#[cfg(target_arch = "wasm32")]
pub fn set_host_clock(seconds: f64) {
    if let Ok(mut slot) = HOST_CLOCK.lock() {
        *slot = if seconds.is_finite() && seconds >= 0.0 {
            Duration::try_from_secs_f64(seconds).ok()
        } else {
            None
        };
    }
}

#[cfg(target_arch = "wasm32")]
fn now() -> Result<SystemTime> {
    let slot = HOST_CLOCK
        .lock()
        .map_err(|_| Error::Io("The playground clock could not be read".to_string()))?;
    let since_epoch = slot.ok_or_else(|| {
        Error::Runtime(
            "time.now() has no clock in the WebAssembly playground: the platform has none for \
             a program to read. The host supplies one — see rb_set_clock in src/wasm.rs."
                .to_string(),
            Span::unknown(),
        )
    })?;

    // `UNIX_EPOCH + d` panics on overflow, and the host's clock is an input a
    // page can set to anything, so the round trip is checked rather than
    // trusted. A value too large for a `Duration` was already recorded as "no
    // clock"; one that fits a `Duration` but not a `SystemTime` gets a clean
    // error here, not an abort.
    UNIX_EPOCH.checked_add(since_epoch).ok_or_else(|| {
        Error::Runtime(
            format!(
                "The playground's clock is at {since_epoch:?}, which is not an instant \
                     this platform can represent"
            ),
            Span::unknown(),
        )
    })
}

/// The current instant, shared by `time.now()` and a logging record's
/// timestamp.
///
/// The two read one clock on purpose: a record and a `time.now()` taken in the
/// same program should agree, and the playground supplies only one clock
/// through `set_host_clock`. Calling `SystemTime::now()` directly would panic
/// on `wasm32-unknown-unknown`, where the logging module used to take its
/// timestamp from `chrono::Utc::now()` and abort the whole module instead of
/// writing a record.
pub(crate) fn current_instant() -> Result<SystemTime> {
    #[cfg(test)]
    if let Some(instant) = TEST_CLOCK.with(Cell::get) {
        return Ok(instant);
    }
    now()
}

/// The whole seconds `timestamp` names, counted from the Unix epoch, for
/// `chrono` to format.
///
/// `SystemTime + Duration` panics when the addition overflows, and it does so
/// from inside `std`, past every `Result` in this crate — `time.format(1e300)`
/// aborted the process. The range is therefore checked here: a timestamp that
/// is not finite or past what a date can name is a `Runtime` error, while a
/// fractional timestamp truncates toward zero instead of being refused.
/// `timestamp as u64` is not usable for the conversion: it saturates, so
/// a negative timestamp would have quietly formatted as the epoch rather than
/// as 1969.
#[cfg(test)]
fn seconds_for_format(timestamp: f64, span: Span) -> Result<i64> {
    seconds_for_instant(timestamp, "time.format", span)
}

/// The whole seconds a builtin that names an instant should read.
///
/// Shared by `time.format`, `time.from_unix` and the timezone builtins: all
/// take a number counted from the epoch and all must agree on which instants
/// exist. The builtin's name is a parameter so a refusal says which call the
/// program wrote.
fn seconds_for_instant(timestamp: f64, builtin: &str, span: Span) -> Result<i64> {
    if !timestamp.is_finite() {
        return Err(Error::Runtime(
            format!("{builtin} requires a finite number of seconds, got {timestamp}"),
            span,
        ));
    }
    // A timestamp with a fractional part is floored, matching POSIX
    // `timespec` division: the whole second it names is the one that contains
    // it. `time.format(1.5)` is one second after the epoch and
    // `time.format(-0.5)` is `1969-12-31T23:59:59Z`, one second before it.
    // Truncating toward zero instead put every pre-epoch fraction in the epoch
    // second, which named an instant a full second later than the input.
    // `i64::MAX` seconds is far past the last instant a `SystemTime` can hold,
    // and `chrono` cannot format one either, so the range is bounded here
    // rather than by whichever of the two overflows first. A timestamp before
    // the epoch is *not* out of range: 1969 is a real year, and this function
    // hands the seconds back for `chrono` to format, so `time.format(-1)` is
    // 1969-12-31 rather than an error.
    const MAX_SECONDS: f64 = 253_402_300_800.0; // 10000-01-01T00:00:00Z
    if timestamp < -MAX_SECONDS || timestamp > MAX_SECONDS {
        return Err(Error::Runtime(
            format!("{builtin} cannot represent {timestamp} seconds from 1970-01-01T00:00:00Z"),
            span,
        ));
    }
    Ok(timestamp.floor() as i64)
}

/// The UTC instant a numeric timestamp names, keeping its sub-second part.
///
/// The floor names the whole second; the remainder is rounded to the nearest
/// nanosecond (an `f64` cannot hold more precision than that at any date
/// `chrono` accepts). A rounding carry past the end of the second is added to
/// the whole second, so `-0.5` becomes `-1` seconds plus `500_000_000`
/// nanoseconds — `1969-12-31T23:59:59.500Z` — and `time.unix` reads it back as
/// `-0.5`. Both `time.format` and `time.from_unix` use this one conversion so
/// they name the same instant for the same input.
fn instant_for_timestamp(
    timestamp: f64,
    builtin: &str,
    span: Span,
) -> Result<chrono::DateTime<chrono::Utc>> {
    let mut seconds = seconds_for_instant(timestamp, builtin, span)?;
    let fraction = timestamp - timestamp.floor();
    let mut nanos = (fraction * 1_000_000_000.0).round() as i64;
    if nanos >= 1_000_000_000 {
        seconds = seconds.saturating_add(1);
        nanos -= 1_000_000_000;
    }
    const MAX_SECONDS: i64 = 253_402_300_800; // 10000-01-01T00:00:00Z
    if seconds > MAX_SECONDS || (seconds == MAX_SECONDS && nanos > 0) {
        return Err(Error::Runtime(
            format!("{builtin} cannot represent {timestamp} seconds from 1970-01-01T00:00:00Z"),
            span,
        ));
    }
    chrono::DateTime::from_timestamp(seconds, nanos as u32).ok_or_else(|| {
        Error::Runtime(
            format!("{builtin} cannot represent {timestamp} seconds from 1970-01-01T00:00:00Z"),
            span,
        )
    })
}

/// Monotonic nanoseconds since a fixed process-local origin.
///
/// The origin is never tied to the wall clock: adjusting the wall clock
/// forward or backward cannot move this counter backwards. On native targets
/// `Instant` is the source; in the playground the WASI host clock supplies the
/// monotonic counter, which only ever advances through its explicit monotonic
/// calls and never follows the host's wall clock.
#[cfg(not(target_arch = "wasm32"))]
fn monotonic_nanos() -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let origin = ORIGIN.get_or_init(std::time::Instant::now);
    u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(target_arch = "wasm32")]
fn monotonic_nanos() -> u64 {
    crate::wasm::host_monotonic_ns()
}

/// A refusal from the one text-to-date parser, naming where it stopped.
///
/// The position is a byte offset into `text`, which is also a character offset
/// because every accepted byte is ASCII. The offending characters are quoted
/// with `text.get`, so a position inside a multi-byte character is reported
/// without slicing through it.
fn date_parse_error(text: &str, pos: usize, builtin: &str, expected: &str, span: Span) -> Error {
    let found = text
        .get(pos..)
        .map(|rest| rest.chars().take(12).collect::<String>())
        .unwrap_or_default();
    let found = if found.is_empty() {
        "the end of the text".to_string()
    } else {
        format!("`{found}`")
    };
    Error::Runtime(
        format!("{builtin} could not parse at position {pos}: expected {expected}, found {found}"),
        span,
    )
}

/// Reads exactly `count` ASCII digits at `pos`, leaving `pos` after them.
fn date_digits(
    text: &str,
    pos: &mut usize,
    count: usize,
    label: &str,
    builtin: &str,
    span: Span,
) -> Result<u32> {
    let bytes = text.as_bytes();
    let start = *pos;
    let mut value: u32 = 0;
    for offset in 0..count {
        let Some(byte) = bytes.get(start + offset) else {
            return Err(date_parse_error(
                text,
                start,
                builtin,
                &format!("{count} digits for the {label}"),
                span,
            ));
        };
        if !byte.is_ascii_digit() {
            return Err(date_parse_error(
                text,
                start + offset,
                builtin,
                &format!("{count} digits for the {label}"),
                span,
            ));
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    *pos = start + count;
    Ok(value)
}

/// Reads the year, which is one or more digits and may carry a sign.
///
/// Four digits is ISO-8601's ordinary form; one to three are accepted because
/// the old `time.unix` went through chrono's `%Y` parser, which reads them, and
/// old callers must keep their answers. More than four are accepted because
/// `time.format` and `to_text` write the shared window's last instant as
/// chrono's expanded year `+10000`, and `time.unix` must read back what those
/// builtins write. The old `%Y` parser rejected years above 9999; this parser
/// is what widens the window, and `unix_seconds_for` refuses anything beyond it.
fn date_year(text: &str, pos: &mut usize, builtin: &str, span: Span) -> Result<i32> {
    let bytes = text.as_bytes();
    let start = *pos;
    let sign = match bytes.get(*pos) {
        Some(b'-') => {
            *pos += 1;
            -1
        }
        Some(b'+') => {
            *pos += 1;
            1
        }
        _ => 1,
    };
    let digits_start = *pos;
    while matches!(bytes.get(*pos), Some(byte) if byte.is_ascii_digit()) {
        *pos += 1;
    }
    if *pos == digits_start {
        return Err(date_parse_error(
            text,
            digits_start,
            builtin,
            "a year of at least one digit",
            span,
        ));
    }
    let value: i64 = text[digits_start..*pos].parse().map_err(|_| {
        date_parse_error(text, start, builtin, "a year that fits the calendar", span)
    })?;
    let signed = sign * value;
    i32::try_from(signed)
        .map_err(|_| date_parse_error(text, start, builtin, "a year that fits the calendar", span))
}

/// One character that the layout requires, such as the `-` between fields.
fn date_expect(
    text: &str,
    pos: &mut usize,
    wanted: u8,
    builtin: &str,
    expected: &str,
    span: Span,
) -> Result<()> {
    if text.as_bytes().get(*pos) != Some(&wanted) {
        return Err(date_parse_error(text, *pos, builtin, expected, span));
    }
    *pos += 1;
    Ok(())
}

/// Parses the ISO-8601 timestamp forms the `time` module accepts.
///
/// Accepted: `YYYY-MM-DD` (the year is one or more digits), optionally followed
/// by `T` (or a space) and `HH:MM:SS`, an optional fraction of one to nine
/// digits after `.` or `,`, and an optional `Z` or `±HH:MM` offset. A timestamp
/// without a zone is read as UTC, the same stance date arithmetic already has.
/// The offset is applied, so the answer is always the UTC reading of the
/// instant the text named.
///
/// Not accepted: leap seconds (`:60`), a fraction with no digits or more than
/// nine, a `HH:MM` time with no seconds, an offset without minutes, trailing
/// characters, and a date that does not exist (30 February, 29 February in a
/// common year). Every refusal is a `Runtime` error naming `builtin` and the
/// byte position where the expected text stopped matching.
fn parse_iso8601(text: &str, builtin: &str, span: Span) -> Result<NaiveDateTime> {
    parse_iso8601_parts(text, builtin, span).map(|(instant, _)| instant)
}

/// Parses an ISO-8601 timestamp and reports whether the text carried an
/// explicit `Z` or `±HH:MM` offset alongside the UTC reading.
fn parse_iso8601_parts(text: &str, builtin: &str, span: Span) -> Result<(NaiveDateTime, bool)> {
    let mut pos = 0;
    let year_start = pos;
    let year = date_year(text, &mut pos, builtin, span)?;
    date_expect(text, &mut pos, b'-', builtin, "a '-' after the year", span)?;
    let month_start = pos;
    let month = date_digits(text, &mut pos, 2, "month", builtin, span)?;
    if !(1..=12).contains(&month) {
        return Err(date_parse_error(
            text,
            month_start,
            builtin,
            "a month from 1 to 12",
            span,
        ));
    }
    date_expect(text, &mut pos, b'-', builtin, "a '-' after the month", span)?;
    let day_start = pos;
    let day = date_digits(text, &mut pos, 2, "day", builtin, span)?;
    if !(1..=31).contains(&day) {
        return Err(date_parse_error(
            text,
            day_start,
            builtin,
            "a day from 1 to 31",
            span,
        ));
    }
    let date = NaiveDate::from_ymd_opt(year, month, day).ok_or_else(|| {
        // `from_ymd_opt` also refuses a year outside the calendar's range.
        // Blaming the day for `999999-01-01` named a field that was valid, so
        // the year is checked separately and the refusal points at it.
        if NaiveDate::from_ymd_opt(year, 1, 1).is_none() {
            date_parse_error(
                text,
                year_start,
                builtin,
                "a year the calendar can represent",
                span,
            )
        } else {
            date_parse_error(
                text,
                day_start,
                builtin,
                "a day that exists in that month",
                span,
            )
        }
    })?;
    if pos == text.len() {
        return Ok((date.and_time(NaiveTime::MIN), false));
    }
    if !matches!(text.as_bytes().get(pos), Some(b'T') | Some(b' ')) {
        return Err(date_parse_error(
            text,
            pos,
            builtin,
            "a 'T' or a space between the date and the time",
            span,
        ));
    }
    pos += 1;
    let hour_start = pos;
    let hour = date_digits(text, &mut pos, 2, "hour", builtin, span)?;
    if hour > 23 {
        return Err(date_parse_error(
            text,
            hour_start,
            builtin,
            "an hour from 0 to 23",
            span,
        ));
    }
    date_expect(text, &mut pos, b':', builtin, "a ':' after the hour", span)?;
    let minute_start = pos;
    let minute = date_digits(text, &mut pos, 2, "minute", builtin, span)?;
    if minute > 59 {
        return Err(date_parse_error(
            text,
            minute_start,
            builtin,
            "a minute from 0 to 59",
            span,
        ));
    }
    date_expect(
        text,
        &mut pos,
        b':',
        builtin,
        "a ':' after the minute",
        span,
    )?;
    let second_start = pos;
    let second = date_digits(text, &mut pos, 2, "second", builtin, span)?;
    if second > 59 {
        return Err(date_parse_error(
            text,
            second_start,
            builtin,
            "a second from 0 to 59 (leap seconds are not accepted)",
            span,
        ));
    }
    let mut nanos = 0u32;
    if matches!(text.as_bytes().get(pos), Some(b'.') | Some(b',')) {
        pos += 1;
        let fraction_start = pos;
        while matches!(text.as_bytes().get(pos), Some(byte) if byte.is_ascii_digit()) {
            pos += 1;
        }
        let digits = pos - fraction_start;
        if digits == 0 {
            return Err(date_parse_error(
                text,
                pos,
                builtin,
                "one to nine digits after the decimal mark",
                span,
            ));
        }
        if digits > 9 {
            return Err(date_parse_error(
                text,
                fraction_start,
                builtin,
                "at most nine digits after the decimal mark",
                span,
            ));
        }
        let fraction: u32 = text[fraction_start..pos].parse().map_err(|_| {
            date_parse_error(
                text,
                fraction_start,
                builtin,
                "a whole number of fractional-second digits",
                span,
            )
        })?;
        nanos = fraction * 10u32.pow(9 - digits as u32);
    }
    let mut offset_seconds: i64 = 0;
    let mut explicit_offset = false;
    match text.as_bytes().get(pos) {
        None => {}
        Some(b'Z') => {
            explicit_offset = true;
            pos += 1;
        }
        Some(byte @ (b'+' | b'-')) => {
            explicit_offset = true;
            let sign = if *byte == b'-' { -1 } else { 1 };
            pos += 1;
            let offset_hour_start = pos;
            let offset_hour = date_digits(text, &mut pos, 2, "offset hour", builtin, span)?;
            if offset_hour > 23 {
                return Err(date_parse_error(
                    text,
                    offset_hour_start,
                    builtin,
                    "an offset hour from 0 to 23",
                    span,
                ));
            }
            date_expect(
                text,
                &mut pos,
                b':',
                builtin,
                "a ':' between the offset's hours and minutes",
                span,
            )?;
            let offset_minute_start = pos;
            let offset_minute = date_digits(text, &mut pos, 2, "offset minute", builtin, span)?;
            if offset_minute > 59 {
                return Err(date_parse_error(
                    text,
                    offset_minute_start,
                    builtin,
                    "an offset minute from 0 to 59",
                    span,
                ));
            }
            offset_seconds = sign * i64::from(offset_hour * 3600 + offset_minute * 60);
        }
        Some(_) => {
            return Err(date_parse_error(
                text,
                pos,
                builtin,
                "a 'Z' or a ±HH:MM offset",
                span,
            ))
        }
    }
    if pos != text.len() {
        return Err(date_parse_error(
            text,
            pos,
            builtin,
            "the end of the timestamp",
            span,
        ));
    }
    let time = NaiveTime::from_hms_nano_opt(hour, minute, second, nanos)
        .ok_or_else(|| date_parse_error(text, hour_start, builtin, "a real clock time", span))?;
    let local = date.and_time(time);
    let offset = TimeDelta::try_seconds(offset_seconds)
        .ok_or_else(|| date_parse_error(text, hour_start, builtin, "a real offset", span))?;
    let instant = local.checked_sub_signed(offset).ok_or_else(|| {
        date_parse_error(
            text,
            hour_start,
            builtin,
            "a timestamp the calendar can represent after applying the offset",
            span,
        )
    })?;
    Ok((instant, explicit_offset))
}

/// Reads the fixed layout `time.unix` accepted before the shared ISO parser.
///
/// `chrono`'s `%Y-%m-%d %H:%M:%S` reads one- or two-digit month, day, hour,
/// minute and second fields and accepts the leap second `:60`. The ISO parser
/// is deliberately stricter, so `time.unix` falls back to this layout after it
/// refuses, keeping the answers old callers already had. `time.parse` does not
/// use this fallback: its one-argument surface is the ISO forms only.
fn parse_legacy_unix_text(text: &str) -> Option<NaiveDateTime> {
    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok()
}

/// Reads `text` with a caller-chosen layout, the shape another system emits.
///
/// The layout is a `chrono` format string, the same language `time.format`
/// writes. A layout with a zone (`%z`, `%:z`, `%Z`, `%+`) yields the UTC
/// reading of the instant; a zone-free layout is read as UTC, the stance every
/// date value has. A date-only layout answers midnight.
///
/// The three parsers are tried in order because `chrono` splits the job: only
/// `DateTime` reads an offset, only `NaiveDateTime` reads a clock time without
/// one, and only `NaiveDate` reads a date on its own. A layout that cannot be
/// read at all is refused before any parsing, rather than handing a malformed
/// layout to a parser whose failure would not say why.
fn parse_with_layout(text: &str, format: &str, builtin: &str, span: Span) -> Result<NaiveDateTime> {
    if StrftimeItems::new(format).any(|item| matches!(item, Item::Error)) {
        return Err(Error::Runtime(
            format!("{builtin} does not understand the format {format:?}"),
            span,
        ));
    }
    if let Ok(instant) = chrono::DateTime::parse_from_str(text, format) {
        return Ok(instant.naive_utc());
    }
    if let Ok(date) = NaiveDateTime::parse_from_str(text, format) {
        return Ok(date);
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, format) {
        return Ok(date.and_time(NaiveTime::MIN));
    }
    Err(Error::Runtime(
        format!("{builtin} could not read {text:?} with the layout {format:?}"),
        span,
    ))
}

/// Formats a date with a caller-chosen layout, refusing a layout `chrono`
/// cannot read rather than letting its display panic.
///
/// `Item::Error` catches text that is not a layout at all. Some layouts parse
/// but cannot format — `%#z` is the parse-only permissive offset — and those
/// fail inside chrono's writer with `fmt::Error`, which `to_string` would turn
/// into a panic. Writing into a `String` keeps that failure an ordinary
/// `Result` the caller can catch.
///
/// The instant is a UTC `DateTime`, not a naive one, so a layout that renders a
/// zone (`%Z`, `%z`, `%+`) names UTC instead of rendering nothing. Date values
/// are read as UTC before they reach here.
fn formatted_date<Tz>(
    date: chrono::DateTime<Tz>,
    format: &str,
    builtin: &str,
    span: Span,
) -> Result<Value>
where
    Tz: TimeZone,
    Tz::Offset: std::fmt::Display,
{
    if StrftimeItems::new(format).any(|item| matches!(item, Item::Error)) {
        return Err(Error::Runtime(
            format!("{builtin} does not understand the format {format:?}"),
            span,
        ));
    }
    let mut rendered = String::new();
    write!(rendered, "{}", date.format(format)).map_err(|_| {
        Error::Runtime(
            format!("{builtin} does not understand the format {format:?}"),
            span,
        )
    })?;
    Ok(Value::Text(rendered))
}

/// Reports an unknown timezone with the invalid name and the builtin that asked.
fn unknown_zone_error(builtin: &str, zone: &str, span: Span) -> Error {
    Error::Runtime(format!("{builtin}: unknown timezone '{zone}'"), span)
}

/// Converts one instant argument — a UTC date, a numeric timestamp or an ISO
/// text — into the naive UTC reading used by every timezone lookup.
fn zone_instant_argument(
    value: Option<&Value>,
    builtin: &str,
    span: Span,
    allow_zoned_text: bool,
) -> Result<NaiveDateTime> {
    match value.map(Value::kind) {
        Some(ValueKind::Date(date)) => Ok(*date),
        Some(ValueKind::Number(timestamp)) => {
            Ok(instant_for_timestamp(timestamp, builtin, span)?.naive_utc())
        }
        Some(ValueKind::Text(text)) => {
            let (instant, has_explicit_offset) = parse_iso8601_parts(&text, builtin, span)?;
            if has_explicit_offset && !allow_zoned_text {
                return Err(Error::Runtime(
                    format!(
                        "{builtin}: text {text:?} carries an explicit offset; use a bare \
                         local wall-clock text or a date value"
                    ),
                    span,
                ));
            }
            Ok(instant)
        }
        _ => Err(Error::Runtime(
            format!("{builtin} requires a timezone name and an instant"),
            span,
        )),
    }
}

/// Reads a timezone/instant pair in either order and checks the zone name.
///
/// Both `time.offset_seconds("America/New_York", 0)` and
/// `time.offset_seconds(0, "America/New_York")` are accepted, matching the
/// value-first ordering of `time.format` without forcing a reader who starts
/// from the zone to reverse it by hand.
fn zone_and_instant(
    args: &[Value],
    builtin: &str,
    span: Span,
    allow_zoned_text: bool,
) -> Result<(String, NaiveDateTime)> {
    if args.len() != 2 {
        return Err(Error::Runtime(
            format!("{builtin} requires a timezone name and an instant"),
            span,
        ));
    }
    // Decide which argument is the zone without parsing the other yet, so an
    // unknown zone is always reported as the invalid zone name even when the
    // instant beside it is also malformed.
    let (zone_index, instant_index) = match (args[0].kind(), args[1].kind()) {
        (ValueKind::Text(first), ValueKind::Text(second)) => {
            if crate::tz::has_zone(&first) {
                (0, 1)
            } else if crate::tz::has_zone(&second) {
                (1, 0)
            } else if parse_iso8601(&first, builtin, span).is_ok()
                && parse_iso8601(&second, builtin, span).is_err()
            {
                // The first text is already an instant, so the second one is
                // the zone spelling that failed to resolve; report it rather
                // than blaming the timestamp.
                (1, 0)
            } else {
                (0, 1)
            }
        }
        (ValueKind::Text(_), _) => (0, 1),
        (_, ValueKind::Text(_)) => (1, 0),
        _ => {
            return Err(Error::Runtime(
                format!("{builtin} requires a timezone name and an instant"),
                span,
            ))
        }
    };
    let zone = match args[zone_index].kind() {
        ValueKind::Text(zone) => zone.to_string(),
        _ => {
            return Err(Error::Runtime(
                format!("{builtin} requires a timezone name and an instant"),
                span,
            ))
        }
    };
    if !crate::tz::has_zone(&zone) {
        return Err(unknown_zone_error(builtin, &zone, span));
    }
    let instant = zone_instant_argument(args.get(instant_index), builtin, span, allow_zoned_text)?;
    Ok((zone, instant))
}

/// The local wall-clock reading and fixed offset of an instant in `zone`.
fn localize_in_zone(
    zone: &str,
    utc: NaiveDateTime,
    builtin: &str,
    span: Span,
) -> Result<(NaiveDateTime, FixedOffset)> {
    if !crate::tz::has_zone(zone) {
        return Err(unknown_zone_error(builtin, zone, span));
    }
    let offset = crate::tz::offset_seconds(zone, utc.and_utc().timestamp())
        .ok_or_else(|| unknown_zone_error(builtin, zone, span))?;
    let local = crate::tz::local_time(zone, utc)
        .map_err(|error| Error::Runtime(format!("{builtin}: {error}"), span))?;
    let fixed =
        FixedOffset::east_opt(offset).ok_or_else(|| unknown_zone_error(builtin, zone, span))?;
    Ok((local, fixed))
}

/// Formats a local reading at a known fixed offset with a caller-chosen layout.
fn format_zoned_datetime(
    local: NaiveDateTime,
    offset: FixedOffset,
    format: &str,
    builtin: &str,
    span: Span,
) -> Result<Value> {
    let datetime = offset
        .from_local_datetime(&local)
        .single()
        .ok_or_else(|| Error::Runtime(format!("{builtin}: local time is out of range"), span))?;
    formatted_date(datetime, format, builtin, span)
}

/// The epoch seconds `time.unix` reports for a date value.
///
/// The same window `seconds_for_format` uses, so the two agree on both sides. A
/// date outside it is a catchable `Runtime` error naming `time.unix` rather
/// than a number no other builtin will take.
///
/// The window ends exactly at `10000-01-01T00:00:00Z`, so a fraction in that
/// final second is past the end even though the whole second it truncates to
/// is still the boundary. Checking only the whole second let
/// `+10000-01-01T00:00:00.5Z` through, and the number it produced was one
/// `time.format` refuses. The fraction is part of the instant, so it is part
/// of the bound.
fn unix_seconds_for(date: NaiveDateTime, builtin: &str, span: Span) -> Result<i64> {
    let seconds = date.and_utc().timestamp();
    const MAX_SECONDS: i64 = 253_402_300_800; // 10000-01-01T00:00:00Z
    let past_the_end = seconds > MAX_SECONDS || (seconds == MAX_SECONDS && date.nanosecond() > 0);
    if seconds < -MAX_SECONDS || past_the_end {
        return Err(Error::Runtime(
            format!(
                "{builtin} cannot represent {} as seconds from 1970-01-01T00:00:00Z",
                crate::value::date_text(date)
            ),
            span,
        ));
    }
    Ok(seconds)
}

/// How long `time.sleep` should wait, given the number the program passed.
///
/// `Duration::from_secs_f64` panics on a negative, NaN, infinite, or
/// overflowing argument, and it does so from inside `core`, past every `Result`
/// in this crate: `time.sleep(-1)` unwound the interpreter thread and replaced
/// the program's failure with "The interpreter thread stopped unexpectedly", so
/// a Redblue `try`/`catch error` could not catch it. That is the same defect
/// class this phase exists to remove, one function away.
///
/// `Duration::try_from_secs_f64` is the same conversion reported as a `Result`,
/// so the refusal is ordinary. The upper bound is not a guess: `try_from_secs_f64`
/// rejects past `u64::MAX` nanoseconds' worth of seconds, and the bound below is
/// strictly inside what it accepts, so the sleep always reaches `thread::sleep`
/// as a real `Duration`.
///
/// A fractional sleep keeps the behaviour it always had — `time.sleep(0.25)`
/// waits 250ms — so this refuses only what would panic, and says which of the
/// three reasons it is refusing.
/// Carries out a sleep [`sleep_duration`] already agreed to.
///
/// `std::thread::sleep` panics on `wasm32-unknown-unknown` — there is no thread
/// to put it on — and a panic there aborts the whole module instance instead of
/// failing one run, so a playground whose `time.sleep` took the page down with
/// it would be worse than one that says it cannot. Blocking the module's only
/// thread would freeze the page besides. So the playground refuses, and says so:
/// the *request* was valid, and `sleep_duration` has already refused the
/// arguments no sleep could honour. The wait is the whole of what this cannot
/// do; nothing about how a program uses the time it waited is affected, because
/// no program gets past this line.
#[cfg(not(target_arch = "wasm32"))]
fn sleep_for(duration: Duration, _span: Span) -> Result<()> {
    std::thread::sleep(duration);
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn sleep_for(duration: Duration, span: Span) -> Result<()> {
    Err(Error::Runtime(
        format!(
            "time.sleep cannot wait in the WebAssembly playground: the module has one thread \
             and blocking it would freeze the page. The request for {duration:?} was valid; \
             the playground cannot carry it out."
        ),
        span,
    ))
}

fn sleep_duration(seconds: f64, span: Span) -> Result<Duration> {
    if !seconds.is_finite() {
        return Err(Error::Runtime(
            format!("time.sleep requires a finite number of seconds, got {seconds}"),
            span,
        ));
    }
    if seconds < 0.0 {
        return Err(Error::Runtime(
            format!("time.sleep requires a number of seconds that is not negative, got {seconds}"),
            span,
        ));
    }
    const MAX_SLEEP_SECONDS: f64 = 31_536_000.0; // one year
    if seconds > MAX_SLEEP_SECONDS {
        return Err(Error::Runtime(
            format!("time.sleep cannot wait {seconds} seconds, at most {MAX_SLEEP_SECONDS}"),
            span,
        ));
    }
    Duration::try_from_secs_f64(seconds).map_err(|_| {
        Error::Runtime(
            format!("time.sleep requires a number of seconds it can wait, got {seconds}"),
            span,
        )
    })
}

/// A whole-number argument to a date builtin, refusing a fraction or a value
/// that is not a finite number.
fn whole_argument(
    args: &[Value],
    index: usize,
    builtin: &str,
    component: &str,
    span: Span,
) -> Result<i64> {
    let Some(n) = args.get(index).and_then(Value::as_number) else {
        return Err(Error::Runtime(
            format!("{builtin} requires a whole number for {component}"),
            span,
        ));
    };
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(Error::Runtime(
            format!("{builtin} requires a whole number for {component}, got {n}"),
            span,
        ));
    }
    if n < i64::MIN as f64 || n > i64::MAX as f64 {
        return Err(Error::Runtime(
            format!("{builtin} cannot represent {n} as {component}"),
            span,
        ));
    }
    Ok(n as i64)
}

/// `time.date` and `time.datetime`: six components, or three, as a naive date.
fn date_from_arguments(
    args: &[Value],
    builtin: &str,
    with_time: bool,
    span: Span,
) -> Result<NaiveDateTime> {
    let expected = if with_time { 6 } else { 3 };
    if args.len() != expected {
        return Err(Error::Runtime(
            format!("{builtin} requires {expected} numbers"),
            span,
        ));
    }
    let year = i32::try_from(whole_argument(args, 0, builtin, "year", span)?)
        .map_err(|_| Error::Runtime(format!("{builtin} cannot represent that year"), span))?;
    let month = u32::try_from(whole_argument(args, 1, builtin, "month", span)?)
        .map_err(|_| Error::Runtime(format!("{builtin} cannot represent that month"), span))?;
    let day = u32::try_from(whole_argument(args, 2, builtin, "day", span)?)
        .map_err(|_| Error::Runtime(format!("{builtin} cannot represent that day"), span))?;
    let date = NaiveDate::from_ymd_opt(year, month, day).ok_or_else(|| {
        Error::Runtime(
            format!("{builtin} was given {year}-{month:02}-{day:02}, which is not a real date"),
            span,
        )
    })?;
    if !with_time {
        return Ok(date.and_time(NaiveTime::MIN));
    }
    let hour = whole_argument(args, 3, builtin, "hour", span)?;
    let minute = whole_argument(args, 4, builtin, "minute", span)?;
    let second = whole_argument(args, 5, builtin, "second", span)?;
    let hour = u32::try_from(hour)
        .map_err(|_| Error::Runtime(format!("{builtin} cannot represent that hour"), span))?;
    let minute = u32::try_from(minute)
        .map_err(|_| Error::Runtime(format!("{builtin} cannot represent that minute"), span))?;
    let second = u32::try_from(second)
        .map_err(|_| Error::Runtime(format!("{builtin} cannot represent that second"), span))?;
    date.and_hms_opt(hour, minute, second).ok_or_else(|| {
        Error::Runtime(
            format!(
                "{builtin} was given {year}-{month:02}-{day:02} \
                 {hour:02}:{minute:02}:{second:02}, which is not a real time"
            ),
            span,
        )
    })
}

/// The date a date-arithmetic builtin was given, refusing any other kind.
fn expect_date(value: Option<&Value>, builtin: &str, span: Span) -> Result<NaiveDateTime> {
    match value.and_then(Value::kind_ref) {
        Some(ValueKind::Date(date)) => Ok(**date),
        Some(other) => Err(Error::Runtime(
            format!(
                "{builtin} requires a date, but was given a {}",
                other.type_name()
            ),
            span,
        )),
        None => match value {
            Some(value) => Err(Error::Runtime(
                format!(
                    "{builtin} requires a date, but was given a {}",
                    value.type_name()
                ),
                span,
            )),
            None => Err(Error::Runtime(format!("{builtin} requires a date"), span)),
        },
    }
}

/// `time.duration`: a signed number of seconds, with millisecond precision.
fn duration_from_arguments(args: &[Value], span: Span) -> Result<TimeDelta> {
    let Some(seconds) = args.first().and_then(Value::as_number) else {
        return Err(Error::Runtime(
            "time.duration requires a number of seconds".to_string(),
            span,
        ));
    };
    if !seconds.is_finite() {
        return Err(Error::Runtime(
            format!("time.duration requires a finite number of seconds, got {seconds}"),
            span,
        ));
    }
    let milliseconds = (seconds * 1000.0).round();
    if milliseconds < i64::MIN as f64 || milliseconds > i64::MAX as f64 {
        return Err(Error::Runtime(
            format!("time.duration cannot represent {seconds} seconds"),
            span,
        ));
    }
    TimeDelta::try_milliseconds(milliseconds as i64).ok_or_else(|| {
        Error::Runtime(
            format!("time.duration cannot represent {seconds} seconds"),
            span,
        )
    })
}

/// `time.add_years` and `time.add_months`: calendar arithmetic that clamps a
/// day past the end of the target month.
fn add_calendar(
    span: Span,
    date: NaiveDateTime,
    amount: i64,
    months_per_unit: i64,
    builtin: &str,
) -> Result<Value> {
    let months = amount
        .checked_mul(months_per_unit)
        .ok_or_else(|| Error::Runtime(format!("{builtin} cannot move the date that far"), span))?;
    let magnitude = months.unsigned_abs();
    if magnitude > i32::MAX as u64 {
        return Err(Error::Runtime(
            format!("{builtin} cannot move the date that far"),
            span,
        ));
    }
    let moved = if months >= 0 {
        date.checked_add_months(Months::new(magnitude as u32))
    } else {
        date.checked_sub_months(Months::new(magnitude as u32))
    };
    moved
        .map(|d| Value::Date(Box::new(d)))
        .ok_or_else(|| Error::Runtime(format!("{builtin} cannot move the date that far"), span))
}

/// `time.add_days` and friends: a fixed span, with no daylight-saving rule.
fn add_fixed(
    span: Span,
    date: NaiveDateTime,
    delta: Option<TimeDelta>,
    builtin: &str,
) -> Result<Value> {
    let delta = delta
        .ok_or_else(|| Error::Runtime(format!("{builtin} cannot move the date that far"), span))?;
    date.checked_add_signed(delta)
        .map(|d| Value::Date(Box::new(d)))
        .ok_or_else(|| Error::Runtime(format!("{builtin} cannot move the date that far"), span))
}

// ============================================================ the seeded draws

// The state the `random*` builtins draw from, per thread.
//
// It used to be `SystemTime::now()`. A clock is the worst possible source for
// this: it is monotonically non-decreasing, so consecutive draws come out
// strictly increasing rather than spread over the range, `random(1, 1)`
// answered whatever the low digits of the instant were because it took no
// arguments at all, and nothing a program printed was reproducible — which is
// AGENTS.md 3.1.4 broken, and a precondition of the bootstrap fixed point with
// it.
//
// `random_seed(n)` sets this. A program that never seeds gets a fixed
// `DEFAULT_SEED` rather than a clock reading, so the language is deterministic
// by default and a program has to *ask* for variation it cannot reproduce.
// That is the direction the failure should be hard to get into.
//
// `Cell<u64>` rather than an `AtomicU64` or a mutex: the state is thread-local,
// so `cargo test` running several tests in parallel cannot interleave two
// tests' draws and make a pinned sequence unreproducible, and no draw pays for
// a lock. A Redblue program is single-threaded — `crate::interpreter` runs one — so
// thread-local *is* process-local here.
thread_local! {
    static RANDOM_STATE: Cell<u64> = const { Cell::new(DEFAULT_SEED) };
}

/// The seed a program that never calls `random_seed` draws from.
///
/// Fixed, not derived from anything: the default has to be as reproducible as an
/// explicit seed, or the determinism above is only for programs that remember to
/// ask for it. The value is arbitrary — nothing depends on it being this one,
/// and no golden output is pinned to it.
const DEFAULT_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// The mixing function of SplitMix64: a bijection on `u64` with every input bit
/// reaching every output bit.
///
/// This is the whole generator. A linear congruential step would also be short,
/// but its low bits are the high bits of the previous step and the low bits are
/// what `random(0, 100)` selects on, so an LCG modulo 101 walks its draw in a
/// short cycle instead of spreading.
const fn splitmix64(state: u64) -> u64 {
    let mut z = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The next 64 random bits, advancing the generator.
fn next_bits() -> u64 {
    RANDOM_STATE.with(|state| {
        let next = splitmix64(state.get());
        state.set(next);
        next
    })
}

/// A draw in `[0, 1)`, from the top 53 bits — the most an `f64` can name without
/// rounding, so every one of the `2^53` steps is equally likely to produce it.
fn next_unit() -> f64 {
    (next_bits() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
}

/// Seeds this thread's draws, so everything after is reproducible from `seed`.
pub fn seed_random(seed: u64) {
    RANDOM_STATE.with(|state| state.set(splitmix64(seed)));
}

/// A whole-number draw from the inclusive range `[min, max]`.
///
/// Both ends are inclusive because that is what makes `random(5, 5)` answer
/// `5`: a range with one member has one answer, and a half-open range would give
/// `random(5, 5)` a span of zero. The members are the whole numbers in the
/// range, so `[0, 100]` has 101 of them and 200 draws can name at most 101.
///
/// The members are `ceil(min)..=floor(max)`, and every answer is one of them —
/// never a fraction and never a step past the high end. That is what makes the
/// draw whole-valued when a program writes a fractional bound: the members of
/// `[0, 100.5]` are `0..=100`, not `0..=100.5`, so the draw is `100` and never
/// `100.5` or `101`. Scaling the width directly got that wrong, because
/// `0 + floor(u * 101.5)` is `101` when `u` is near 1 — outside the range, and
/// with `min` fractional it is not even a whole number.
///
/// A range with no whole number in it — `[0.2, 0.8]` — has no member to name,
/// so it is refused rather than answered with a fraction this draw does not
/// promise. That is a different question from a reversed range, and both are
/// refused by name.
///
/// `min` above `max` is a range with no member either, and is refused rather
/// than answered from the reversed range: silently swapping the ends would make
/// `random(10, 1)` a working call, which is not what the program wrote.
fn random_int(span: Span, min: f64, max: f64) -> Result<Value> {
    if min > max {
        return Err(Error::Runtime(
            format!("random: the low end {min} is above the high end {max}"),
            span,
        ));
    }
    // `-1e308` to `1e308` is a perfectly ordinary range a program might write
    // and it holds whole numbers; the width check below is about whether the
    // *number of members* is measurable, not about whether the ends are.
    let low = min.ceil();
    let high = max.floor();
    if low > high {
        return Err(Error::Runtime(
            format!(
                "random: the range {min} to {max} has no whole number in it, and this \
                 draw names whole numbers"
            ),
            span,
        ));
    }
    // `high - low + 1` is infinity for a range as wide as `-1e308` to `1e308`, and
    // a draw out of a member count no double can name is not a number this
    // language can hold.
    let width = high - low + 1.0;
    if !width.is_finite() {
        return Err(Error::Runtime(
            "random: the range is too wide to measure in a number".to_string(),
            span,
        ));
    }
    // `2^53` is the largest member count whose members are all exactly
    // representable, so above it the modulo would be biased toward the low end by
    // more than the language can name. Such a range is still drawn from, by
    // scaling, which stays inside `[low, high]` because the width is a whole
    // number of members and the last step is clamped to it.
    let draw = if width <= MAX_EXACT_WIDTH {
        low + (next_bits() % width as u64) as f64
    } else {
        low + (next_unit() * width).floor().min(width - 1.0)
    };
    Value::number(draw, span)
}

/// The widest integer range every member of which is exactly representable as
/// an `f64`, so that modulo over it names members evenly.
const MAX_EXACT_WIDTH: f64 = 9_007_199_254_740_992.0; // 2^53

/// A float draw from `[min, max)`, the range `random_number` has always meant.
///
/// `min` above `max` is refused for the same reason `random` refuses it.
fn random_float(span: Span, min: f64, max: f64) -> Result<Value> {
    if min > max {
        return Err(Error::Runtime(
            format!("random_number: the low end {min} is above the high end {max}"),
            span,
        ));
    }
    // `max - min` overflows for a range as ordinary as `-1e308` to `1e308`,
    // which is a number that does not exist. `min + r * inf` is then infinity,
    // or `NaN` when `r` is zero, and `Value::number` refuses both.
    Value::number(min + next_unit() * (max - min), span)
}

/// The `min` and `max` a range builtin was given.
///
/// A single argument is the high end and zero is the low end, so
/// `random_number(10)` is `[0, 10)` and `random(6)` is `[0, 6]` — the dice
/// spelling. No arguments is the unit range for `random_number` and `[0, 100]`
/// for `random`.
///
/// A non-number is refused rather than read as zero: `random("a", 1)` used to
/// answer a draw out of `[0, 1)` because the argument was ignored, which is a
/// working call that means nothing.
fn random_range(span: Span, name: &str, args: &[Value], default_max: f64) -> Result<(f64, f64)> {
    let refusal = || Error::Runtime(format!("{name} requires numbers, as in {name}(1, 6)"), span);
    match args {
        [] => Ok((0.0, default_max)),
        [max] => match max.as_number() {
            Some(max) => Ok((0.0, max)),
            None => Err(refusal()),
        },
        [min, max, ..] => match (min.as_number(), max.as_number()) {
            (Some(min), Some(max)) => Ok((min, max)),
            _ => Err(refusal()),
        },
    }
}

/// `input`: the prompt goes out, one line comes back.
///
/// The prompt goes through [`crate::wasm::emit`] for the same reason `say` does
/// — a page that can collect the answer's program but not its prompt would show
/// a program reading input with nothing to show for it.
///
/// `ask` is not a second spelling of this. It is a **freed keyword**: the lexer
/// reserved it, no parser arm read it, and phase-049 gave it back as an
/// ordinary identifier — `tests/keyword_reservation_test.rs` pins that a program
/// may write `set ask to 1`. Registering it here would take back a word the
/// language has promised to give away, so `ask "n"` is `Unknown variable 'ask'`
/// and stays that way. `input` is the name; there is no `console.input`.
#[cfg(not(target_arch = "wasm32"))]
fn read_line(args: &[Value], span: Span) -> Result<String> {
    if let Some(prompt) = args.first().and_then(Value::as_text) {
        crate::wasm::emit(prompt);
    }
    let mut input = String::new();
    std::io::stdin()
        .read_line(&mut input)
        .map_err(|e| Error::Runtime(e.to_string(), span))?;
    // Only the line terminator goes, and only when there is one. `read_line`
    // keeps whatever it read, so a pipe that ends without a newline — `printf
    // abc`, or a file whose last line has none — hands back `"abc"`, and
    // `input.pop()` dropped its `c`: the answer was a different text from the
    // one that was typed. A `\r` is dropped only after a `\n`, so a lone `\r`
    // inside the text stays where it is.
    let line = input.strip_suffix('\n').unwrap_or(&input);
    Ok(line.strip_suffix('\r').unwrap_or(line).to_string())
}

/// The playground refuses, the way `network` and `time.sleep` do.
///
/// `wasm32-unknown-unknown` has no stdin, so `std::io::stdin` there cannot
/// return: the read blocks forever, which on the module's only thread is a frozen
/// page rather than a failure a page can display. There is nothing to prompt
/// with either — the program has no user to ask — so the honest answer is the
/// refusal below rather than an empty string that would read as "the user pressed
/// enter".
#[cfg(target_arch = "wasm32")]
fn read_line(_args: &[Value], span: Span) -> Result<String> {
    Err(Error::Runtime(
        "input is not available in the WebAssembly playground: a program there has no terminal \
         to read from. Run it with the native rb binary to read a line of input."
            .to_string(),
        span,
    ))
}

/// The memory behind one `lru_cache`-decorated function.
///
/// Entries are kept oldest-first. A hit moves its entry to the end and a miss
/// inserts at the end, so the front is always the least recently used and is
/// what eviction removes when the size would pass the stated capacity.
///
/// A linear scan rather than a hash map because a key is a `Vec<Value>` and a
/// Redblue value may contain a list, a record or a function; the capacity is
/// small enough that comparison is the right cost. Two calls with equal
/// arguments are one entry, with function values matched by identity rather
/// than by the language's structural equality; see [`cache_key_eq`].
#[derive(Debug, Clone)]
pub struct CacheEntry {
    /// The answer the decorated callable gave for the key.
    pub value: Value,
    /// The callee frame's own scope when the answer was recorded.
    ///
    /// A postcondition checked on a cache hit runs in a fresh frame that did
    /// not execute the body, so the body locals it may name are restored from
    /// this snapshot instead of coming from a second run of the body.
    pub frame: CapturedScope,
}

#[derive(Debug, Clone)]
pub struct LruCache {
    capacity: usize,
    entries: Vec<(Vec<Value>, CacheEntry)>,
}

impl LruCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Vec::new(),
        }
    }

    /// The whole entry recorded for `args`, including the frame snapshot, made
    /// the most recently used entry by the read.
    pub fn get_entry(&mut self, args: &[Value]) -> Option<CacheEntry> {
        let index = self
            .entries
            .iter()
            .position(|(remembered, _)| cache_key_eq(remembered, args))?;
        let entry = self.entries.remove(index);
        let cached = entry.1.clone();
        self.entries.push(entry);
        Some(cached)
    }

    /// The remembered entries, oldest first.
    ///
    /// The cycle collector walks these as edges: the argument key, the
    /// remembered answer and the frame snapshot are strong references the
    /// cache owns.
    pub(crate) fn entries(&self) -> &[(Vec<Value>, CacheEntry)] {
        &self.entries
    }

    /// Moves the remembered entries out, for iterative teardown of a function
    /// value whose cache holds deep structures.
    pub(crate) fn into_entries(self) -> Vec<(Vec<Value>, CacheEntry)> {
        self.entries
    }

    /// Drops every remembered answer, keeping the capacity for the next run.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Records `value` and its callee frame snapshot for `args`, evicting the
    /// least recently used entry when the cache is already at its capacity.
    pub fn insert_entry(&mut self, args: &[Value], value: Value, frame: CapturedScope) {
        if self.capacity == 0 {
            return;
        }
        if let Some(index) = self
            .entries
            .iter()
            .position(|(remembered, _)| cache_key_eq(remembered, args))
        {
            self.entries.remove(index);
        }
        while self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries
            .push((args.to_vec(), CacheEntry { value, frame }));
    }
}

/// A bounded regional bump arena for one fiber's short-lived allocations.
///
/// The arena reserves a fixed byte budget when it is created and hands out
/// aligned slices by advancing a single cursor. An allocation never asks the
/// global allocator for memory, so two fibers with their own arenas never
/// contend on a heap lock. [`ArenaScope`] records the cursor when a scoped task
/// begins and rewinds it in O(1) when the task leaves — whether it returns,
/// fails, or unwinds — so the whole region is reclaimed at once and the same
/// bytes are ready for the next task.
///
/// The budget is allocated once, with a base address aligned to
/// [`RegionArena::MAX_SUPPORTED_ALIGNMENT`], so every slice whose offset is a
/// multiple of `alignment` is also aligned in memory. The allocation is zeroed
/// by the allocator, which on the usual platforms maps fresh zero pages lazily:
/// creating an arena does not fault the whole budget in, and every byte a slice
/// can read is initialised.
///
/// Every scope is a *generation*. The arena remembers which generations are
/// still open and stamps each handle with the generation that allocated it, so
/// a handle stops naming live bytes the moment its region is rewound or reset —
/// even when a later allocation is handed the very same offset. An offset check
/// alone cannot do that: bytes reclaimed from one task are routinely reissued to
/// the next one, and a stale handle that passed a bare bounds check would
/// silently read its successor's data.
pub struct RegionArena {
    /// Process-wide identity, so a handle minted by one arena is never accepted
    /// by another even when both start at the same offset and generation.
    id: u64,
    /// The over-aligned, zero-initialised byte budget. Allocated once in
    /// [`RegionArena::try_new`] and released in `Drop`; it never grows and never
    /// falls back to the heap.
    storage: NonNull<u8>,
    /// The exact layout `storage` was allocated with, so `Drop` deallocates
    /// with the same size and alignment and `capacity` reads the budget.
    layout: Layout,
    cursor: usize,
    allocations: usize,
    /// The generations that are still open, outermost first. The first entry is
    /// the arena's own generation, which only [`RegionArena::reset`] retires.
    generations: Vec<u64>,
    /// The next generation to hand out. Generations are never reissued, so a
    /// retired handle can never come back to life.
    next_generation: u64,
}

// SAFETY: `RegionArena` uniquely owns its buffer. Moving the arena to another
// thread moves that ownership, and no other handle can alias the bytes.
unsafe impl Send for RegionArena {}
// SAFETY: `&RegionArena` only exposes `&[u8]` reads through `slice`; every
// mutation requires `&mut self`, which the borrow checker already serialises.
unsafe impl Sync for RegionArena {}

impl Drop for RegionArena {
    fn drop(&mut self) {
        if self.layout.size() == 0 {
            return;
        }
        // SAFETY: `storage` was allocated in `try_new` with exactly this
        // layout, is still live, and is uniquely owned by `self` here.
        unsafe { dealloc(self.storage.as_ptr(), self.layout) };
    }
}

/// Source of unique arena identities for the lifetime of the process.
static NEXT_ARENA_ID: AtomicU64 = AtomicU64::new(1);

impl RegionArena {
    /// How many nested scopes the arena can track before its generation stack
    /// has to grow. Reserving the common depth up front keeps opening a scope
    /// allocation-free, like the bump allocations it wraps. The reservation is
    /// comfortably deeper than the fiber-task nesting the arena is built for.
    const OPEN_GENERATIONS_RESERVED: usize = 64;
}

/// An aligned byte range handed out by a [`RegionArena`].
///
/// The handle is an offset, a length, the generation of the region that
/// produced it, and the identity of the arena it belongs to rather than a
/// borrow, so a task can allocate several regions before reading any of them. A
/// handle only names live bytes while its arena matches and its generation is
/// still open; [`RegionArena::slice`] refuses one from a rewound scope, a reset
/// arena, or a different arena with a `RuntimeError` instead of reading bytes a
/// later allocation or another task now owns.
/// A handle from one arena can never be used against another, and a handle
/// whose scope was rewound or whose arena was reset is refused even when the
/// same offset is later reissued.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ArenaSlice {
    arena: u64,
    offset: usize,
    len: usize,
    generation: u64,
}

impl std::fmt::Debug for ArenaSlice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArenaSlice")
            .field("offset", &self.offset)
            .field("len", &self.len)
            .field("generation", &self.generation)
            .finish()
    }
}

impl ArenaSlice {
    /// Where this slice starts inside the arena's byte budget.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// How many bytes this slice holds.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether this slice holds no bytes at all.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The region generation that handed out this slice.
    ///
    /// Two handles with the same offset and length but different generations
    /// name different allocations: the older one is stale.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl RegionArena {
    /// The largest byte budget an arena accepts: 1 GiB.
    ///
    /// The budget is allocated once at construction, so an unbounded request
    /// would either fault the whole range in (a page-fault loop) or be killed by
    /// the OOM killer after an overcommitted reservation succeeds. This ceiling
    /// turns such a request into a clean [`Error::Runtime`] instead. Fibers
    /// allocate KiB-sized regions, so 1 GiB is far above any real budget.
    pub const MAX_CAPACITY: usize = 1024 * 1024 * 1024;

    /// The strictest alignment an allocation may request: 16 bytes.
    ///
    /// The buffer's base address is aligned to this value, so an offset that is
    /// a multiple of any power-of-two alignment up to 16 is also aligned in
    /// memory. A larger request is refused cleanly rather than silently
    /// returning a pointer that is not aligned as promised.
    pub const MAX_SUPPORTED_ALIGNMENT: usize = 16;

    /// Creates an arena with a fixed budget of `capacity` bytes.
    ///
    /// The budget is the arena's entire bound: no allocation can grow it or
    /// fall back to the heap, so exhausting it is always a clean failure. A
    /// budget that cannot be reserved at all is reported as a `RuntimeError`;
    /// use [`RegionArena::new`] when a panic is acceptable instead.
    ///
    /// # Errors
    ///
    /// Returns `Error::Runtime` if `capacity` exceeds
    /// [`RegionArena::MAX_CAPACITY`] or the allocation cannot be reserved.
    pub fn try_new(capacity: usize) -> Result<Self> {
        if capacity > Self::MAX_CAPACITY {
            return Err(Error::Runtime(
                format!(
                    "arena capacity {capacity} exceeds the maximum arena capacity {}",
                    Self::MAX_CAPACITY
                ),
                Span::new(1, 1),
            ));
        }
        let layout =
            Layout::from_size_align(capacity, Self::MAX_SUPPORTED_ALIGNMENT).map_err(|_| {
                Error::Runtime(
                    format!("arena cannot lay out its {capacity}-byte budget"),
                    Span::new(1, 1),
                )
            })?;
        let storage = if capacity == 0 {
            NonNull::dangling()
        } else {
            // `alloc_zeroed` asks the allocator for zeroed storage, so every
            // byte a slice can read is initialised without an eager memset over
            // the whole budget in this module.
            // SAFETY: `layout` has a non-zero size, and the returned pointer is
            // checked for null before it is stored.
            let pointer = unsafe { alloc_zeroed(layout) };
            NonNull::new(pointer).ok_or_else(|| {
                Error::Runtime(
                    format!("arena cannot reserve its {capacity}-byte budget"),
                    Span::new(1, 1),
                )
            })?
        };
        let mut generations = Vec::with_capacity(Self::OPEN_GENERATIONS_RESERVED);
        generations.push(0);
        Ok(Self {
            id: NEXT_ARENA_ID.fetch_add(1, Ordering::Relaxed),
            storage,
            layout,
            cursor: 0,
            allocations: 0,
            generations,
            next_generation: 1,
        })
    }

    /// Creates an arena with a fixed budget of `capacity` bytes.
    ///
    /// The budget is the arena's entire bound: no allocation can grow it or
    /// fall back to the heap, so exhausting it is always a clean failure.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` exceeds [`RegionArena::MAX_CAPACITY`] or cannot be
    /// reserved. Use [`RegionArena::try_new`] to receive that failure as a
    /// clean `RuntimeError`.
    pub fn new(capacity: usize) -> Self {
        Self::try_new(capacity).expect("arena capacity must be within the ceiling and reservable")
    }

    /// The total byte budget this arena may hand out.
    pub fn capacity(&self) -> usize {
        self.layout.size()
    }

    /// How many bytes the live region currently holds.
    pub fn used(&self) -> usize {
        self.cursor
    }

    /// How many bytes remain before the budget is exhausted.
    pub fn remaining(&self) -> usize {
        self.capacity() - self.cursor
    }

    /// How many non-empty slices are currently live in the enclosing region.
    ///
    /// A scope drop restores the count that was live when it opened, so the
    /// counter tracks live allocations rather than a cumulative total since
    /// the arena was created.
    pub fn allocations(&self) -> usize {
        self.allocations
    }

    /// Opens a scoped task region at the current cursor.
    ///
    /// Everything allocated through the returned [`ArenaScope`] is reclaimed in
    /// O(1) when it is dropped, on success and on failure alike, and the
    /// generation it opened is retired so no handle from it can be read again.
    /// Scopes nest: an inner scope rewinds only to where it began.
    pub fn scope(&mut self) -> ArenaScope<'_> {
        let start = self.cursor;
        let start_allocations = self.allocations;
        let generation = self.open_generation();
        ArenaScope {
            arena: self,
            start,
            start_allocations,
            generation,
        }
    }

    /// Reclaims every byte in the arena in O(1) and retires every handle it has
    /// handed out so far, including the handles of scopes still open.
    pub fn reset(&mut self) {
        self.cursor = 0;
        self.allocations = 0;
        self.generations.clear();
        let generation = self.mint_generation();
        self.generations.push(generation);
    }

    /// Mints a generation that has never been open before.
    fn mint_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        // A 64-bit generation counter is never exhausted in practice; saturating
        // keeps the arena panic-free, and even a saturated reuse stays
        // memory-safe because liveness also requires the bytes to be inside the
        // live region.
        self.next_generation = self.next_generation.saturating_add(1);
        generation
    }

    /// Opens a generation that stays live until its scope drops.
    fn open_generation(&mut self) -> u64 {
        let generation = self.mint_generation();
        self.generations.push(generation);
        generation
    }

    /// Retires `generation` for good: its bytes are live no more.
    fn close_generation(&mut self, generation: u64) {
        // Scopes nest, so the scope being dropped always owns the top entry and
        // popping keeps teardown O(1). The scan is a defensive fallback for a
        // future caller that retires out of order.
        if self.generations.last() == Some(&generation) {
            self.generations.pop();
        } else {
            self.generations.retain(|open| *open != generation);
        }
    }

    /// The generation new allocations are stamped with.
    fn current_generation(&self) -> u64 {
        // The arena's own generation is always present, so this never falls
        // back in practice; if it somehow did, stamping 0 (a retired
        // generation) makes the handle unreadable rather than unsafe.
        self.generations.last().copied().unwrap_or(0)
    }

    /// Reserves an aligned byte range of `size` bytes.
    ///
    /// `alignment` must be a non-zero power of two no larger than
    /// [`RegionArena::MAX_SUPPORTED_ALIGNMENT`], so the returned range is
    /// aligned both in offset and in memory. A request that would pass the
    /// arena's budget leaves the cursor untouched and returns a catchable
    /// [`Error::Runtime`] naming the arena rather than aborting.
    pub fn alloc(&mut self, span: Span, size: usize, alignment: usize) -> Result<ArenaSlice> {
        if alignment == 0 || !alignment.is_power_of_two() {
            return Err(Error::Runtime(
                format!(
                    "arena allocation alignment must be a non-zero power of two, got {alignment}"
                ),
                span,
            ));
        }
        if alignment > Self::MAX_SUPPORTED_ALIGNMENT {
            return Err(Error::Runtime(
                format!(
                    "arena allocation alignment {alignment} exceeds the maximum supported alignment {}",
                    Self::MAX_SUPPORTED_ALIGNMENT
                ),
                span,
            ));
        }
        if size == 0 {
            return Ok(ArenaSlice {
                arena: self.id,
                offset: self.cursor,
                len: 0,
                generation: self.current_generation(),
            });
        }

        let aligned = self
            .cursor
            .checked_add(alignment - 1)
            .map(|cursor| cursor & !(alignment - 1))
            .filter(|aligned| *aligned >= self.cursor)
            .ok_or_else(|| self.exhausted(span, size, alignment))?;
        let end = aligned
            .checked_add(size)
            .filter(|end| *end <= self.capacity())
            .ok_or_else(|| self.exhausted(span, size, alignment))?;

        self.cursor = end;
        self.allocations = self.allocations.saturating_add(1);
        Ok(ArenaSlice {
            arena: self.id,
            offset: aligned,
            len: size,
            generation: self.current_generation(),
        })
    }

    /// Copies `bytes` into a newly reserved aligned range and returns its handle.
    pub fn alloc_bytes(
        &mut self,
        span: Span,
        bytes: &[u8],
        alignment: usize,
    ) -> Result<ArenaSlice> {
        let slice = self.alloc(span, bytes.len(), alignment)?;
        // SAFETY: `slice` names a live range inside the zero-initialised
        // budget and is not aliased during this copy.
        let target = unsafe {
            std::slice::from_raw_parts_mut(self.storage.as_ptr().add(slice.offset), slice.len)
        };
        target.copy_from_slice(bytes);
        Ok(slice)
    }

    /// Reads a live slice allocated from this arena.
    ///
    /// A handle whose scope has been rewound or whose arena has been reset is
    /// refused with a `RuntimeError` at `span` instead of reading reclaimed
    /// bytes. The range check behind the generation test is a defensive
    /// assertion: every minted handle ends at the cursor of its own live
    /// generation, so the generation check is the reachable refusal.
    pub fn slice(&self, span: Span, slice: ArenaSlice) -> Result<&[u8]> {
        let end = self
            .live_end(slice)
            .map_err(|refusal| self.refuse_slice(span, refusal))?;
        let len = end - slice.offset;
        // SAFETY: `live_end` proved `offset..offset + len` lies inside the
        // allocated budget, which was zero-initialised at construction.
        Ok(unsafe { std::slice::from_raw_parts(self.storage.as_ptr().add(slice.offset), len) })
    }

    /// Mutably reads a live slice allocated from this arena.
    pub fn slice_mut(&mut self, span: Span, slice: ArenaSlice) -> Result<&mut [u8]> {
        let end = self
            .live_end(slice)
            .map_err(|refusal| self.refuse_slice(span, refusal))?;
        let len = end - slice.offset;
        // SAFETY: `live_end` proved the range is inside the budget, and
        // `&mut self` guarantees exclusive access for the borrow's lifetime.
        Ok(unsafe { std::slice::from_raw_parts_mut(self.storage.as_ptr().add(slice.offset), len) })
    }

    /// Where `slice` ends when the handle still names live bytes.
    ///
    /// The generation check is what makes a reused offset safe: the bytes must
    /// still belong to the region that allocated them, not merely sit inside the
    /// live cursor. The bounds check is a defensive guard: handles are minted
    /// at the cursor and the cursor only shrinks when a generation retires, so
    /// it does not independently reject a reachable handle.
    fn live_end(&self, slice: ArenaSlice) -> std::result::Result<usize, SliceRefusal> {
        if slice.arena != self.id {
            return Err(SliceRefusal::ForeignArena);
        }
        if !self.generations.contains(&slice.generation) {
            return Err(SliceRefusal::RetiredGeneration);
        }
        slice
            .offset
            .checked_add(slice.len)
            .filter(|end| *end <= self.cursor)
            .ok_or(SliceRefusal::RetiredGeneration)
    }

    fn exhausted(&self, span: Span, size: usize, alignment: usize) -> Error {
        Error::Runtime(
            format!(
                "arena out of memory: requested {size} bytes aligned to {alignment} with {} of \
                 {} bytes remaining",
                self.remaining(),
                self.capacity()
            ),
            span,
        )
    }

    fn refuse_slice(&self, span: Span, refusal: SliceRefusal) -> Error {
        let message = match refusal {
            SliceRefusal::ForeignArena => "arena slice belongs to a different arena",
            SliceRefusal::RetiredGeneration => {
                "arena slice is stale: its scope was rewound or the arena was reset"
            }
        };
        Error::Runtime(message.to_string(), span)
    }
}

/// Why a handle could not be resolved inside an arena.
enum SliceRefusal {
    ForeignArena,
    RetiredGeneration,
}

/// A scoped task region inside a [`RegionArena`].
///
/// Dropping the scope rewinds the arena to the cursor it had when the scope
/// opened, in O(1), whether the task returned normally, returned an error, or
/// unwound from a panic, and retires the generation it opened so its handles
/// stay refused even after the same offsets are reissued. Nested scopes rewind
/// only their own allocations.
pub struct ArenaScope<'a> {
    arena: &'a mut RegionArena,
    start: usize,
    start_allocations: usize,
    /// The generation this scope opened; retired when the scope drops.
    generation: u64,
}

impl ArenaScope<'_> {
    /// The total byte budget of the arena this scope belongs to.
    pub fn capacity(&self) -> usize {
        self.arena.capacity()
    }

    /// How many bytes are live in the arena, including bytes from outer scopes.
    pub fn used(&self) -> usize {
        self.arena.used()
    }

    /// How many bytes remain in the arena's budget.
    pub fn remaining(&self) -> usize {
        self.arena.remaining()
    }

    /// How many non-empty slices are live in the arena.
    pub fn allocations(&self) -> usize {
        self.arena.allocations()
    }

    /// Opens a nested scope at the current cursor.
    pub fn scope(&mut self) -> ArenaScope<'_> {
        self.arena.scope()
    }

    /// Reserves an aligned byte range, failing cleanly past the arena budget.
    pub fn alloc(&mut self, span: Span, size: usize, alignment: usize) -> Result<ArenaSlice> {
        self.arena.alloc(span, size, alignment)
    }

    /// Copies `bytes` into a newly reserved aligned range.
    pub fn alloc_bytes(
        &mut self,
        span: Span,
        bytes: &[u8],
        alignment: usize,
    ) -> Result<ArenaSlice> {
        self.arena.alloc_bytes(span, bytes, alignment)
    }

    /// Reads a live slice allocated through this scope or an enclosing one.
    pub fn slice(&self, span: Span, slice: ArenaSlice) -> Result<&[u8]> {
        self.arena.slice(span, slice)
    }

    /// Mutably reads a live slice allocated through this scope or an enclosing one.
    pub fn slice_mut(&mut self, span: Span, slice: ArenaSlice) -> Result<&mut [u8]> {
        self.arena.slice_mut(span, slice)
    }
}

impl Drop for ArenaScope<'_> {
    fn drop(&mut self) {
        self.arena.cursor = self.start;
        self.arena.allocations = self.start_allocations;
        self.arena.close_generation(self.generation);
    }
}

/// Whether two argument lists are the same `lru_cache` key.
///
/// The language's `is` compares two function values by name, parameters and
/// captured bindings, because two closures from one declaration over equal
/// environments are interchangeable. A cache key cannot use that equality: two
/// different declarations can produce functions with the same name, parameters
/// and captures but different bodies, and one must never answer from the
/// other's entry. A function in a key is therefore matched by its identity, and
/// the rule reaches through lists and records because a function can be an
/// item or a field. Every other kind of value keeps the language's equality.
fn cache_key_eq(left: &[Value], right: &[Value]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| cache_value_eq(a, b))
}

fn cache_value_eq(left: &Value, right: &Value) -> bool {
    left.with_kind(|left_kind| {
        right.with_kind(|right_kind| match (left_kind, right_kind) {
            (ValueKind::Function(a), ValueKind::Function(b)) => a.id == b.id,
            (ValueKind::List(a), ValueKind::List(b)) => cache_key_eq(a, b),
            (ValueKind::Record(a), ValueKind::Record(b)) => {
                a.len() == b.len()
                    && a.iter().all(|(name, value)| {
                        b.get(name)
                            .is_some_and(|other| cache_value_eq(value, other))
                    })
            }
            (ValueKind::Object(a), ValueKind::Object(b)) => {
                if a.name == "deque" && b.name == "deque" {
                    if let Some(equal) = deque_cache_equal(left, right) {
                        return equal;
                    }
                }
                a.name == b.name
                    && a.fields.len() == b.fields.len()
                    && a.fields.iter().all(|(name, value)| {
                        b.fields
                            .get(name)
                            .is_some_and(|other| cache_value_eq(value, other))
                    })
            }
            _ => left == right,
        })
    })
}

/// A `take`/`skip` count as a whole number of items.
///
/// A positive count that is not a whole number is refused rather than silently
/// truncated: there is no such thing as "the first 1.9 items", and rounding
/// would make the caller's arithmetic disappear without a word. The ends are
/// clamped rather than refused: a negative count is zero and a count past the
/// end is the whole list, which is what makes `take(xs, 0)` empty and
/// `skip(xs, 999)` empty without either being an error. A count that is not a
/// finite number is refused, because `NaN` and an infinity have no place in
/// "the first n items".
fn iteration_count(name: &str, count: f64, span: Span) -> Result<usize> {
    if !count.is_finite() {
        return Err(Error::Runtime(
            format!("{name} requires a finite number of items, got {count}"),
            span,
        ));
    }
    if count <= 0.0 {
        return Ok(0);
    }
    if count.fract() != 0.0 {
        return Err(Error::Runtime(
            format!("{name} requires a whole number of items, got {count}"),
            span,
        ));
    }
    Ok(count.trunc() as usize)
}

/// The value `sort` compares for one item: the item itself, or the named field
/// when a field was given.
fn sort_key(span: Span, value: &Value, field: Option<&str>) -> Result<Value> {
    let Some(field) = field else {
        return Ok(value.clone());
    };
    let fields = match value.kind_ref() {
        Some(ValueKind::Record(fields)) => fields,
        Some(ValueKind::Object(object)) => &object.fields,
        _ => {
            return Err(Error::Runtime(
                format!(
                    "sort with a field requires records, but was given a {}",
                    value.type_name()
                ),
                span,
            ))
        }
    };
    fields.get(field).cloned().ok_or_else(|| {
        Error::Runtime(
            format!("sort has no field '{field}' on a {}", value.type_name()),
            span,
        )
    })
}

/// Whether `sort` has a natural ascending order for a value of this kind.
fn sortable_kind(value: &Value) -> bool {
    value.with_kind(|kind| {
        matches!(
            kind,
            ValueKind::Number(_)
                | ValueKind::Text(_)
                | ValueKind::YesNo(_)
                | ValueKind::Decimal(_)
                | ValueKind::BigInt(_)
                | ValueKind::Date(_)
                | ValueKind::Duration(_)
        )
    })
}

/// The ascending order of two values of the same kind.
///
/// The caller has already refused a mixed list, so this compares like with
/// like. `None` from `partial_cmp` cannot happen for a `Value::Number`, because
/// `Value::number` refuses a non-finite number, but it is reported rather than
/// treated as equal so a future value cannot sort by accident.
fn sort_order(span: Span, left: &Value, right: &Value) -> Result<std::cmp::Ordering> {
    let ordering = left.with_kind(|left_kind| {
        right.with_kind(|right_kind| -> Result<Option<std::cmp::Ordering>> {
            match (left_kind, right_kind) {
                (ValueKind::Number(a), ValueKind::Number(b)) => Ok(a.partial_cmp(b)),
                (ValueKind::Text(a), ValueKind::Text(b)) => Ok(Some(a.cmp(b))),
                (ValueKind::YesNo(a), ValueKind::YesNo(b)) => Ok(Some(a.cmp(b))),
                (ValueKind::Decimal(a), ValueKind::Decimal(b)) => Ok(Some(
                    a.compare((**b).clone())
                        .map_err(|message| Error::Runtime(message, span))?,
                )),
                (ValueKind::BigInt(a), ValueKind::BigInt(b)) => Ok(Some(a.cmp(b))),
                (ValueKind::Date(a), ValueKind::Date(b)) => Ok(Some(a.cmp(b))),
                (ValueKind::Duration(a), ValueKind::Duration(b)) => Ok(Some(a.cmp(b))),
                _ => Err(Error::Runtime(
                    format!("sort cannot order a {}", left.type_name()),
                    span,
                )),
            }
        })
    })?;
    ordering.ok_or_else(|| Error::Runtime("sort cannot order these numbers".to_string(), span))
}

/// `sort(list)` and `sort(list, field)`, with a stable sort.
///
/// Rust's `sort_by` is stable, so two records sharing a field value keep the
/// order they had in the input. A list that mixes kinds is refused by name
/// instead of being ordered across kinds: there is no defensible answer to
/// "is a text before a number", and inventing one would make the answer depend
/// on the shape of the list rather than on its values.
fn sorted_list(span: Span, items: &[Value], field: Option<&str>) -> Result<Value> {
    if items.is_empty() {
        return Ok(Value::list(Vec::new()));
    }
    let mut keyed: Vec<(Value, Value)> = items
        .iter()
        .map(|item| {
            let key = sort_key(span, item, field)?;
            Ok((key, item.clone()))
        })
        .collect::<Result<_>>()?;
    let first_kind = keyed[0].0.type_name();
    for (key, _) in &keyed {
        if key.type_name() != first_kind {
            return Err(Error::Runtime(
                format!(
                    "sort cannot order a {} and a {} together",
                    first_kind,
                    key.type_name()
                ),
                span,
            ));
        }
    }
    if !sortable_kind(&keyed[0].0) {
        return Err(Error::Runtime(
            format!("sort cannot order a {}", first_kind),
            span,
        ));
    }
    let mut failure = None;
    keyed.sort_by(|(left, _), (right, _)| {
        if failure.is_some() {
            return std::cmp::Ordering::Equal;
        }
        match sort_order(span, left, right) {
            Ok(ordering) => ordering,
            Err(error) => {
                failure = Some(error);
                std::cmp::Ordering::Equal
            }
        }
    });
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(Value::list(
        keyed.into_iter().map(|(_, item)| item).collect(),
    ))
}

/// The most pairs one `product` call may materialise.
///
/// A builtin call is charged as one step, so the step budget cannot stop a
/// list whose length is the product of its inputs. Two lists of 100,000 items
/// are each buildable under the loop cap, but their product is ten billion
/// pairs — enough to exhaust the host before any guard can run. This bound is
/// the one that call checks before it reserves anything, and exceeding it is a
/// [`Error::Limit`], not a panic.
pub const MAX_PRODUCT_ITEMS: usize = 1_000_000;

const HASH_NOTHING: u8 = 1;
const HASH_NUMBER: u8 = 2;
const HASH_TEXT: u8 = 3;
const HASH_YES_NO: u8 = 4;
const HASH_LIST: u8 = 5;
const HASH_RECORD: u8 = 6;
const HASH_OBJECT_NAME: u8 = 7;
const HASH_OBJECT_FIELDS: u8 = 8;
const HASH_FUNCTION_NAME: u8 = 9;
const HASH_FUNCTION_PARAMS_LEN: u8 = 10;
const HASH_FUNCTION_PARAM: u8 = 11;
const HASH_FUNCTION_SCOPES_LEN: u8 = 12;
const HASH_FIELD_NAME: u8 = 13;
const HASH_BUILTIN: u8 = 14;
const HASH_DATE: u8 = 15;
const HASH_DURATION: u8 = 16;
const HASH_DECIMAL: u8 = 17;
const HASH_BIGINT: u8 = 18;
const HASH_FUNCTION_MODULE_SCOPE: u8 = 19;
const HASH_WEAK: u8 = 20;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn hash_tagged_bytes(tag: u8, bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET ^ u64::from(tag);
    hash = hash.wrapping_mul(FNV_PRIME);
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn hash_tagged_u64(tag: u8, value: u64) -> u64 {
    hash_tagged_bytes(tag, &value.to_le_bytes())
}

fn combine_hash(hash: u64, value: u64) -> u64 {
    (hash ^ value).wrapping_mul(FNV_PRIME)
}

/// The message reported when a collection hash reaches a value that contains
/// itself.
///
/// A hash has to agree with equality, and equality is coinductive: a one-node
/// cycle and a two-node cycle with the same labels compare equal, so hashing a
/// cyclic value by unfolding it would give them different hashes. Until a
/// canonical hash for cycles exists, the walk reports this clean refusal rather
/// than expanding a cycle without bound.
const HASH_CYCLE_LIMIT: &str = "Cannot hash this value: it contains itself and has no stable hash";

/// A pending step in the iterative [`group_value_hash`] walk.
enum HashTask {
    /// Compute the hash of this value and push it onto the result stack.
    Visit(Value),
    /// A container's whole subtree has been hashed; it is no longer on the
    /// active path and may appear again without looking like a cycle.
    Leave(usize),
    /// Combine the field-name hash with the top result.
    CombineFieldName(String),
    /// Pop `len` results and push the ordered list hash.
    FinishList { len: usize },
    /// Pop `len` field contributions and push the fields-map hash.
    FinishFields { tag: u8, len: usize },
    /// Combine an object's name hash with the fields hash on top.
    FinishObjectName { name_hash: u64 },
    /// Pop the per-scope field contributions and finish a function hash.
    FinishFunction {
        prefix: u64,
        scope_counts: Vec<usize>,
    },
    /// Pop `len` item hashes and finish a deque's logical-items hash.
    FinishDeque { len: usize },
}

/// A deterministic hash whose only invariant is that `a == b` implies
/// `hash(a) == hash(b)`.
///
/// `groupby` uses it to find candidate groups without comparing every item
/// with every earlier key. Equality is still [`Value`]'s own, so a collision
/// costs one comparison rather than changing the answer. Record and object
/// fields are combined commutatively because their `IndexMap` equality is
/// order-independent; captured scopes are combined in order because a
/// function's captured stack is. A deque made by `collections` is hashed by
/// the items it holds rather than by its two stack trees, because `Value`
/// equality compares two deques by those items.
///
/// The walk uses an explicit task stack and result stack rather than
/// recursion, so hashing a deeply nested value (for example a 20,000-deep
/// list built by a Redblue loop) is bounded by heap instead of the call stack.
/// It preserves the exact hash values the recursive walk produced, folded in
/// the same child order. The containers on the current path are remembered, so
/// reaching one again is a cycle and returns [`HASH_CYCLE_LIMIT`] rather than
/// expanding without bound (see `phases/phase-178/FINDINGS.md` for why a
/// canonical cyclic hash is a later phase). A value that merely shares a
/// container along two branches is not a cycle and still hashes.
fn group_value_hash(value: &Value) -> std::result::Result<u64, &'static str> {
    let mut tasks = vec![HashTask::Visit(value.clone())];
    let mut results: Vec<u64> = Vec::new();
    let mut active: HashSet<usize> = HashSet::new();
    while let Some(task) = tasks.pop() {
        match task {
            HashTask::Leave(identity) => {
                active.remove(&identity);
            }
            HashTask::Visit(value) => {
                if let Some(identity) = crate::value::value_node_identity(&value) {
                    if !active.insert(identity) {
                        return Err(HASH_CYCLE_LIMIT);
                    }
                    tasks.push(HashTask::Leave(identity));
                }
                value.with_kind(|kind| match kind {
                    ValueKind::Nothing => results.push(hash_tagged_u64(HASH_NOTHING, 0)),
                    ValueKind::Number(number) => {
                        let bits = if *number == 0.0 {
                            0.0f64.to_bits()
                        } else {
                            number.to_bits()
                        };
                        results.push(hash_tagged_u64(HASH_NUMBER, bits));
                    }
                    ValueKind::Text(text) => {
                        results.push(hash_tagged_bytes(HASH_TEXT, text.as_bytes()));
                    }
                    ValueKind::YesNo(flag) => {
                        results.push(hash_tagged_u64(HASH_YES_NO, u64::from(*flag)));
                    }
                    ValueKind::List(items) => {
                        tasks.push(HashTask::FinishList { len: items.len() });
                        for item in items.iter().rev() {
                            tasks.push(HashTask::Visit(item.clone()));
                        }
                    }
                    ValueKind::Record(fields) => {
                        tasks.push(HashTask::FinishFields {
                            tag: HASH_RECORD,
                            len: fields.len(),
                        });
                        queue_hash_field_tasks(fields, &mut tasks);
                    }
                    ValueKind::Object(object) => {
                        if let Some(text) = crate::path::object_text(&object.name, &object.fields) {
                            results.push(hash_tagged_bytes(HASH_TEXT, text.as_bytes()));
                        } else if object.name == "deque" {
                            if let Some(items) = deque_items(&value) {
                                tasks.push(HashTask::FinishDeque { len: items.len() });
                                for item in items.into_iter().rev() {
                                    tasks.push(HashTask::Visit(item));
                                }
                            } else {
                                let name_hash =
                                    hash_tagged_bytes(HASH_OBJECT_NAME, object.name.as_bytes());
                                tasks.push(HashTask::FinishObjectName { name_hash });
                                tasks.push(HashTask::FinishFields {
                                    tag: HASH_OBJECT_FIELDS,
                                    len: object.fields.len(),
                                });
                                queue_hash_field_tasks(&object.fields, &mut tasks);
                            }
                        } else {
                            let name_hash =
                                hash_tagged_bytes(HASH_OBJECT_NAME, object.name.as_bytes());
                            tasks.push(HashTask::FinishObjectName { name_hash });
                            tasks.push(HashTask::FinishFields {
                                tag: HASH_OBJECT_FIELDS,
                                len: object.fields.len(),
                            });
                            queue_hash_field_tasks(&object.fields, &mut tasks);
                        }
                    }
                    ValueKind::Function(function) => {
                        let mut prefix =
                            hash_tagged_bytes(HASH_FUNCTION_NAME, function.name.as_bytes());
                        prefix = combine_hash(
                            prefix,
                            hash_tagged_u64(HASH_FUNCTION_PARAMS_LEN, function.params.len() as u64),
                        );
                        for param in &function.params {
                            prefix = combine_hash(
                                prefix,
                                hash_tagged_bytes(HASH_FUNCTION_PARAM, param.as_bytes()),
                            );
                        }
                        prefix = combine_hash(
                            prefix,
                            hash_tagged_u64(
                                HASH_FUNCTION_SCOPES_LEN,
                                function.captured.len() as u64,
                            ),
                        );
                        if let Some(scope) = function.module_scope() {
                            // Module scopes compare by handle identity, so the
                            // hash only needs their length, not a walk over
                            // every hidden binding and sibling on each call.
                            prefix = combine_hash(
                                prefix,
                                hash_tagged_u64(HASH_FUNCTION_MODULE_SCOPE, scope.len() as u64),
                            );
                        }
                        let scope_counts: Vec<usize> =
                            function.captured.iter().map(|scope| scope.len()).collect();
                        tasks.push(HashTask::FinishFunction {
                            prefix,
                            scope_counts,
                        });
                        for scope in function.captured.iter().rev() {
                            queue_hash_field_tasks(scope, &mut tasks);
                        }
                    }
                    ValueKind::Builtin(name) => {
                        results.push(hash_tagged_bytes(HASH_BUILTIN, name.as_bytes()));
                    }
                    ValueKind::Weak(weak) => {
                        // Weak equality is target identity, and the address is
                        // stable for the target's lifetime, so two weaks to one
                        // allocation share a bucket. The address is process
                        // specific, but every consumer (`groupby`, `counter`,
                        // `collection_pairs_with_hash`) gathers its buckets in
                        // input order, so the address never selects output
                        // order; it only decides candidate equality checks.
                        results.push(hash_tagged_u64(HASH_WEAK, weak.target_address() as u64));
                    }
                    ValueKind::Date(date) => {
                        results.push(hash_tagged_bytes(
                            HASH_DATE,
                            format!("{:?}", date).as_bytes(),
                        ));
                    }
                    ValueKind::Duration(duration) => {
                        results.push(hash_tagged_bytes(
                            HASH_DURATION,
                            format!("{:?}", duration).as_bytes(),
                        ));
                    }
                    ValueKind::Decimal(decimal) => {
                        results.push(decimal.with_canonical_text(|text| {
                            hash_tagged_bytes(HASH_DECIMAL, text.as_bytes())
                        }));
                    }
                    ValueKind::BigInt(bigint) => {
                        // `bigint 42 is 42` is true, so equal values must share a
                        // hash bucket for `groupby`, `Counter` and set-like lookups.
                        // A bigint that no `f64` represents exactly hashes by its
                        // sign and magnitude limbs, without allocating a decimal
                        // string; extra collisions from rounding toward a number are
                        // harmless.
                        let number = bigint.to_f64();
                        if number.is_finite()
                            && compare_bigint_number(bigint, number)
                                == Some(std::cmp::Ordering::Equal)
                        {
                            let bits = if number == 0.0 {
                                0.0f64.to_bits()
                            } else {
                                number.to_bits()
                            };
                            results.push(hash_tagged_u64(HASH_NUMBER, bits));
                        } else {
                            let mut hash =
                                hash_tagged_u64(HASH_BIGINT, u64::from(bigint.signum() < 0));
                            for &limb in bigint.limbs() {
                                hash = combine_hash(
                                    hash,
                                    hash_tagged_u64(HASH_BIGINT, u64::from(limb)),
                                );
                            }
                            results.push(hash);
                        }
                    }
                });
            }
            HashTask::CombineFieldName(name) => {
                let child = results.pop().expect("a visited field has a hash");
                let key = hash_tagged_bytes(HASH_FIELD_NAME, name.as_bytes());
                results.push(combine_hash(key, child));
            }
            HashTask::FinishList { len } => {
                let start = results.len() - len;
                let mut hash = hash_tagged_u64(HASH_LIST, len as u64);
                for item_hash in results.drain(start..) {
                    hash = combine_hash(hash, item_hash);
                }
                results.push(hash);
            }
            HashTask::FinishFields { tag, len } => {
                let start = results.len() - len;
                let mut entries = 0u64;
                for contribution in results.drain(start..) {
                    entries = entries.wrapping_add(contribution);
                }
                results.push(combine_hash(hash_tagged_u64(tag, len as u64), entries));
            }
            HashTask::FinishObjectName { name_hash } => {
                let fields_hash = results
                    .pop()
                    .expect("an object's fields hash is on the stack");
                results.push(combine_hash(name_hash, fields_hash));
            }
            HashTask::FinishFunction {
                prefix,
                scope_counts,
            } => {
                let total: usize = scope_counts.iter().sum();
                let start = results.len() - total;
                let mut hash = prefix;
                {
                    let mut children = results.drain(start..);
                    for count in scope_counts {
                        let mut entries = 0u64;
                        for _ in 0..count {
                            let child = children.next().expect("a captured field has a hash");
                            entries = entries.wrapping_add(child);
                        }
                        hash = combine_hash(hash, entries);
                    }
                }
                results.push(hash);
            }
            HashTask::FinishDeque { len } => {
                let start = results.len() - len;
                let mut hash = hash_tagged_bytes(HASH_OBJECT_NAME, b"deque");
                for item_hash in results.drain(start..) {
                    hash = combine_hash(hash, item_hash);
                }
                hash = combine_hash(hash, hash_tagged_u64(HASH_LIST, len as u64));
                results.push(hash);
            }
        }
    }
    Ok(results.pop().expect("the root value has a hash"))
}

/// Queues one field value and its name combination, in reverse so the task
/// stack pops them in the map's insertion order.
fn queue_hash_field_tasks(fields: &IndexMap<String, Value>, tasks: &mut Vec<HashTask>) {
    for (name, value) in fields.iter().rev() {
        tasks.push(HashTask::CombineFieldName(name.clone()));
        tasks.push(HashTask::Visit(value.clone()));
    }
}

/// The `[key, value]` pairs a Counter or a defaultdict stores.
fn collection_pairs(span: Span, value: &Value, what: &str) -> Result<Vec<(Value, Value)>> {
    collection_pairs_with_hash(span, value, what, group_value_hash)
}

/// The same check with the key hash supplied, so a test can force two distinct
/// keys into one bucket.
///
/// A repeated key is refused rather than letting `count` answer one entry while
/// `most_common` lists both, or letting `put` update the first copy and leave a
/// stale second one. The hash index makes the check expected-linear: a pair is
/// compared only with earlier keys that share its hash. A hash collision is
/// resolved by equality, and a bucket that many distinct keys share costs one
/// comparison per earlier key in that bucket, so the worst case is still
/// quadratic rather than linear.
fn collection_pairs_with_hash<F>(
    span: Span,
    value: &Value,
    what: &str,
    key_hash: F,
) -> Result<Vec<(Value, Value)>>
where
    F: Fn(&Value) -> std::result::Result<u64, &'static str>,
{
    let Some(pairs) = value.as_list() else {
        return Err(Error::Runtime(
            format!("{what} requires a list of [key, value] pairs"),
            span,
        ));
    };
    let mut out: Vec<(Value, Value)> = Vec::with_capacity(pairs.len());
    let mut seen: HashMap<u64, Vec<usize>> = HashMap::new();
    for pair in pairs.iter() {
        let Some(pair) = pair.as_list() else {
            return Err(Error::Runtime(
                format!("{what} requires [key, value] pairs"),
                span,
            ));
        };
        let [key, value] = pair.as_slice() else {
            return Err(Error::Runtime(
                format!("{what} requires [key, value] pairs"),
                span,
            ));
        };
        let hash = key_hash(key).map_err(|message| Error::Runtime(message.to_string(), span))?;
        let candidates = seen.entry(hash).or_default();
        if candidates.iter().any(|&index| out[index].0 == *key) {
            return Err(Error::Runtime(
                format!("{what} has duplicate key {key}"),
                span,
            ));
        }
        candidates.push(out.len());
        out.push((key.clone(), value.clone()));
    }
    Ok(out)
}

fn counter_value(pairs: Vec<(Value, Value)>) -> Value {
    let counts = pairs
        .into_iter()
        .map(|(key, count)| Value::list(vec![key, count]))
        .collect();
    let mut fields = Fields::new();
    fields.insert("counts".to_string(), Value::list(counts));
    fields.insert("missing".to_string(), Value::Number(0.0));
    Value::record(fields)
}

fn counter_parts(span: Span, counter: &Value) -> Result<(Vec<(Value, Value)>, Value)> {
    let Some(ValueKind::Record(fields)) = counter.kind_ref() else {
        return Err(Error::Runtime(
            "a counter is a record made by collections.counter".to_string(),
            span,
        ));
    };
    let Some(counts) = fields.get("counts") else {
        return Err(Error::Runtime(
            "a counter is a record made by collections.counter".to_string(),
            span,
        ));
    };
    let pairs = collection_pairs(span, counts, "a counter")?;
    for (_, count) in &pairs {
        counter_number(span, count)?;
    }
    let Some(missing) = fields.get("missing") else {
        return Err(Error::Runtime(
            "a counter is a record made by collections.counter".to_string(),
            span,
        ));
    };
    Ok((pairs, missing.clone()))
}

fn counter_number(span: Span, value: &Value) -> Result<f64> {
    match (value).kind() {
        ValueKind::Number(number)
            if number.is_finite() && number >= 0.0 && number.fract() == 0.0 =>
        {
            Ok(number)
        }
        _ => Err(Error::Runtime(
            "a counter's count must be a non-negative integer".to_string(),
            span,
        )),
    }
}

fn defaultdict_value(pairs: Vec<(Value, Value)>, factory: Value) -> Value {
    let entries = pairs
        .into_iter()
        .map(|(key, value)| Value::list(vec![key, value]))
        .collect();
    let mut fields = Fields::new();
    fields.insert("entries".to_string(), Value::list(entries));
    fields.insert("factory".to_string(), factory);
    Value::record(fields)
}

fn defaultdict_parts(span: Span, dictionary: &Value) -> Result<(Vec<(Value, Value)>, Value)> {
    let ValueKind::Record(fields) = (dictionary).kind() else {
        return Err(Error::Runtime(
            "a defaultdict is a record made by collections.defaultdict".to_string(),
            span,
        ));
    };
    let Some(entries) = fields.get("entries") else {
        return Err(Error::Runtime(
            "a defaultdict is a record made by collections.defaultdict".to_string(),
            span,
        ));
    };
    let pairs = collection_pairs(span, entries, "a defaultdict")?;
    let Some(factory) = fields.get("factory") else {
        return Err(Error::Runtime(
            "a defaultdict is a record made by collections.defaultdict".to_string(),
            span,
        ));
    };
    Ok((pairs, factory.clone()))
}

fn defaultdict_answer(value: Value, dictionary: Value) -> Value {
    let mut fields = Fields::new();
    fields.insert("value".to_string(), value);
    fields.insert("dict".to_string(), dictionary);
    Value::record(fields)
}

fn deque_error(span: Span) -> Error {
    Error::Runtime("a value made by collections.deque".to_string(), span)
}

/// Refuses a deque that would hold more than [`MAX_DEQUE_ITEMS`].
///
/// The message names both the limit and the length that crossed it, so a
/// constructor or push refusal says what to remove rather than only saying the
/// value is not a deque.
fn deque_budget_error(span: Span, length: usize) -> Error {
    Error::Runtime(
        format!("a deque holds at most {MAX_DEQUE_ITEMS} items, but this one would hold {length}"),
        span,
    )
}

/// The private field that tells a trusted deque from a look-alike object.
///
/// An `object deque` declaration produces a `Record`, not an `Object`, but the
/// marker makes the trust boundary independent of that detail: a trusted deque
/// carries a field whose value is itself an `Object` with a name source cannot
/// bind. A source-declared object cannot produce either the outer `Object` or
/// this inner marker value, so it can never take the trusted path even if a
/// later change makes declarations construct `Object` values.
const DEQUE_MARKER_FIELD: &str = "__collections_deque";
const DEQUE_MARKER_NAME: &str = "__collections_deque_marker";

fn deque_value(front: Value, back: Value) -> Value {
    let mut fields = Fields::new();
    fields.insert("kind".to_string(), Value::Text("deque".to_string()));
    fields.insert("front".to_string(), front);
    fields.insert("back".to_string(), back);
    fields.insert(
        DEQUE_MARKER_FIELD.to_string(),
        Value::object(DEQUE_MARKER_NAME.to_string(), Fields::new()),
    );
    // An `Object` rather than a `Record` because source cannot build one: a
    // deque made here is trusted, while a hand-written record with the same
    // field names is not. Both are accepted by `deque_parts`, but only the
    // trusted object skips the full tree walk on every operation.
    Value::object("deque".to_string(), fields)
}

/// The two stacks of a deque, and whether they came from this module.
///
/// A value made by `collections.deque` is an `Object`, which no Redblue source
/// can construct, so its trees are known good and an operation may trust them.
/// A hand-written record is still accepted for compatibility and for the
/// forged-tree tests, but it is validated all the way down before use: its
/// `size` fields may disagree with its children, and walking every node is what
/// refuses it rather than trusting a `kind` a program can write.
fn deque_parts(span: Span, deque: &Value) -> Result<(Value, Value)> {
    let (front, back, trusted) = match deque.kind_ref() {
        Some(ValueKind::Object(object)) if object.name == "deque" => {
            let Some(ValueKind::Text(kind)) = object.fields.get("kind").and_then(Value::kind_ref)
            else {
                return Err(deque_error(span));
            };
            if kind.as_str() != "deque" {
                return Err(deque_error(span));
            }
            let Some(ValueKind::Object(marker)) = object
                .fields
                .get(DEQUE_MARKER_FIELD)
                .and_then(Value::kind_ref)
            else {
                return Err(deque_error(span));
            };
            if marker.name.as_str() != DEQUE_MARKER_NAME {
                return Err(deque_error(span));
            }
            let Some(front) = object.fields.get("front") else {
                return Err(deque_error(span));
            };
            let Some(back) = object.fields.get("back") else {
                return Err(deque_error(span));
            };
            (front, back, true)
        }
        Some(ValueKind::Record(fields)) => {
            let Some(ValueKind::Text(kind)) = fields.get("kind").and_then(Value::kind_ref) else {
                return Err(deque_error(span));
            };
            if kind.as_str() != "deque" {
                return Err(deque_error(span));
            }
            let Some(front) = fields.get("front") else {
                return Err(deque_error(span));
            };
            let Some(back) = fields.get("back") else {
                return Err(deque_error(span));
            };
            (front, back, false)
        }
        _ => return Err(deque_error(span)),
    };
    if !matches!(front.kind(), ValueKind::List(_)) || !matches!(back.kind(), ValueKind::List(_)) {
        return Err(deque_error(span));
    }
    let mut total = 0usize;
    for stack in [front, back] {
        let Some(ValueKind::List(trees)) = stack.kind_ref() else {
            return Err(deque_error(span));
        };
        for tree in trees.iter() {
            let size = stack_tree_budget(span, tree)?;
            total = total.checked_add(size).ok_or_else(|| deque_error(span))?;
            if total > MAX_DEQUE_ITEMS {
                return Err(deque_budget_error(span, total));
            }
            if !trusted {
                validate_stack_tree(span, tree)?;
            }
        }
    }
    Ok((front.clone(), back.clone()))
}

/// One node visit while walking a stack in pop order or reverse pop order.
enum StackTask {
    Visit(Value),
    Emit(Value),
}

/// A lazy walk over one stack.
///
/// The walk keeps only the tree nodes it still has to visit, so iterating a
/// million-item deque costs O(log n) memory instead of allocating one vector of
/// every item. `reverse` walks the reverse of the stack's pop order, which is
/// the order a deque's `back` contributes to the deque as a whole.
struct StackItems {
    tasks: Vec<StackTask>,
    reverse: bool,
}

impl StackItems {
    fn new(span: Span, stack: Value, reverse: bool) -> Result<Self> {
        let ValueKind::List(trees) = (stack).kind() else {
            return Err(deque_error(span));
        };
        let mut tasks = Vec::with_capacity(trees.len());
        if reverse {
            for tree in trees.iter() {
                tasks.push(StackTask::Visit(tree.clone()));
            }
        } else {
            for tree in trees.iter().rev() {
                tasks.push(StackTask::Visit(tree.clone()));
            }
        }
        Ok(Self { tasks, reverse })
    }

    fn next(&mut self, span: Span) -> Result<Option<Value>> {
        while let Some(task) = self.tasks.pop() {
            match task {
                StackTask::Emit(value) => return Ok(Some(value)),
                StackTask::Visit(tree) => {
                    let parts = stack_tree_node_parts(span, &tree)?;
                    match parts.children {
                        None => return Ok(Some(parts.value)),
                        Some((left, right)) => {
                            if self.reverse {
                                self.tasks.push(StackTask::Emit(parts.value));
                                self.tasks.push(StackTask::Visit(left));
                                self.tasks.push(StackTask::Visit(right));
                            } else {
                                self.tasks.push(StackTask::Visit(right));
                                self.tasks.push(StackTask::Visit(left));
                                return Ok(Some(parts.value));
                            }
                        }
                    }
                }
            }
        }
        Ok(None)
    }
}

/// The items a deque holds, from left to right, one at a time.
///
/// `front` pops from the left and `back` pops from the right, so the logical
/// order is the front's pop order followed by the reverse of the back's. Walking
/// lazily keeps equality and hashing from materialising either deque, so a
/// million-item comparison allocates O(log n) tree cursors rather than two
/// million-item vectors. A malformed value refuses the walk, which lets the
/// caller fall back to structural comparison.
struct DequeItems {
    front: StackItems,
    back: StackItems,
    front_done: bool,
}

impl DequeItems {
    fn new(span: Span, value: &Value) -> Result<Self> {
        let (front, back) = deque_parts(span, value)?;
        Ok(Self {
            front: StackItems::new(span, front, false)?,
            back: StackItems::new(span, back, true)?,
            front_done: false,
        })
    }

    fn next(&mut self, span: Span) -> Result<Option<Value>> {
        if !self.front_done {
            match self.front.next(span)? {
                Some(value) => return Ok(Some(value)),
                None => self.front_done = true,
            }
        }
        self.back.next(span)
    }
}

/// Whether two well-formed deques hold the same items in the same order.
///
/// `None` means at least one side is not a well-formed deque, which lets the
/// caller keep the ordinary structural comparison for a value that only looks
/// like a deque. The walk compares in lockstep, so it stops at the first
/// difference instead of reading both deques to the end.
pub(crate) fn deques_equal(left: &Value, right: &Value) -> Option<bool> {
    let span = Span::new(1, 1);
    let mut left = DequeItems::new(span, left).ok()?;
    let mut right = DequeItems::new(span, right).ok()?;
    loop {
        match (left.next(span).ok()?, right.next(span).ok()?) {
            (None, None) => return Some(true),
            (Some(left), Some(right)) if left == right => {}
            _ => return Some(false),
        }
    }
}

/// The logical items of a well-formed deque, in order.
///
/// `None` means at least one side is not a well-formed deque, which lets the
/// hash caller keep the ordinary structural fields hash for a value that only
/// looks like a deque.
fn deque_items(value: &Value) -> Option<Vec<Value>> {
    let span = Span::new(1, 1);
    let mut items = DequeItems::new(span, value).ok()?;
    let mut collected = Vec::new();
    while let Some(item) = items.next(span).ok()? {
        collected.push(item);
    }
    Some(collected)
}

/// Whether two deques are equal as `lru_cache` keys, comparing their items with
/// the cache's own function-identity rule.
fn deque_cache_equal(left: &Value, right: &Value) -> Option<bool> {
    let span = Span::new(1, 1);
    let mut left = DequeItems::new(span, left).ok()?;
    let mut right = DequeItems::new(span, right).ok()?;
    loop {
        match (left.next(span).ok()?, right.next(span).ok()?) {
            (None, None) => return Some(true),
            (Some(left), Some(right)) if cache_value_eq(&left, &right) => {}
            _ => return Some(false),
        }
    }
}

/// The most logical nodes one deque operation may validate or enumerate.
///
/// A tree node's `size` is the number of logical nodes its root stands for, and
/// a forged tree can reuse one physical child under both branches so that a few
/// records claim an enormous logical tree. Rejecting an over-budget root before
/// walking it keeps a malformed deque from making one operation visit a tree the
/// deque cannot hold.
const MAX_DEQUE_ITEMS: usize = 1_000_000;

/// The size of one node in a deque's persistent stack.
fn stack_tree_size(span: Span, tree: &Value) -> Result<usize> {
    let ValueKind::Record(fields) = (tree).kind() else {
        return Err(deque_error(span));
    };
    let Some(ValueKind::Number(size)) = (fields.get("size")).kind() else {
        return Err(deque_error(span));
    };
    if !size.is_finite() || size < 1.0 || size.fract() != 0.0 || size > usize::MAX as f64 {
        return Err(deque_error(span));
    }
    Ok(size as usize)
}

/// A leaf stack node holding `value`.
fn stack_tree(value: Value) -> Value {
    let mut fields = Fields::new();
    fields.insert("size".to_string(), Value::Number(1.0));
    fields.insert("value".to_string(), value);
    Value::record(fields)
}

/// An internal stack node holding `value` and two equal-sized child trees.
fn stack_node(value: Value, left: Value, right: Value, size: usize) -> Value {
    let mut fields = Fields::new();
    fields.insert("size".to_string(), Value::Number(size as f64));
    fields.insert("value".to_string(), value);
    fields.insert("left".to_string(), left);
    fields.insert("right".to_string(), right);
    Value::record(fields)
}

struct StackTreeParts {
    value: Value,
    children: Option<(Value, Value)>,
}

/// One stack node's value and children, refusing a malformed node.
fn stack_tree_node_parts(span: Span, tree: &Value) -> Result<StackTreeParts> {
    let ValueKind::Record(fields) = (tree).kind() else {
        return Err(deque_error(span));
    };
    let Some(value) = fields.get("value") else {
        return Err(deque_error(span));
    };
    let size = stack_tree_size(span, tree)?;
    match (fields.get("left"), fields.get("right")) {
        (None, None) => {
            if size != 1 {
                return Err(deque_error(span));
            }
            Ok(StackTreeParts {
                value: value.clone(),
                children: None,
            })
        }
        (Some(left), Some(right)) => {
            let left_size = stack_tree_size(span, left)?;
            let right_size = stack_tree_size(span, right)?;
            let expected = left_size
                .checked_add(right_size)
                .and_then(|size| size.checked_add(1))
                .ok_or_else(|| deque_error(span))?;
            if left_size != right_size || size != expected {
                return Err(deque_error(span));
            }
            Ok(StackTreeParts {
                value: value.clone(),
                children: Some((left.clone(), right.clone())),
            })
        }
        _ => Err(deque_error(span)),
    }
}

/// Refuses a tree whose logical size is beyond what one deque may hold.
fn stack_tree_budget(span: Span, tree: &Value) -> Result<usize> {
    let size = stack_tree_size(span, tree)?;
    if size > MAX_DEQUE_ITEMS {
        return Err(deque_budget_error(span, size));
    }
    Ok(size)
}

/// Refuses a tree with any malformed node, not only a malformed root.
///
/// The root's logical size is checked before the walk, and each physical node is
/// visited once, so a forged DAG that shares one child under both branches is
/// either bounded by the budget or refused before the walk starts instead of
/// being walked once per logical occurrence.
fn validate_stack_tree(span: Span, tree: &Value) -> Result<()> {
    stack_tree_budget(span, tree)?;
    let mut seen = HashSet::new();
    let mut pending = vec![tree];
    while let Some(tree) = pending.pop() {
        let Some(ValueKind::Record(fields)) = tree.kind_ref() else {
            return Err(deque_error(span));
        };
        if !seen.insert(Shared::as_ptr(fields) as usize) {
            continue;
        }
        if fields.get("value").is_none() {
            return Err(deque_error(span));
        }
        let size = stack_tree_size(span, tree)?;
        match (fields.get("left"), fields.get("right")) {
            (None, None) => {
                if size != 1 {
                    return Err(deque_error(span));
                }
            }
            (Some(left), Some(right)) => {
                let left_size = stack_tree_size(span, left)?;
                let right_size = stack_tree_size(span, right)?;
                let expected = left_size
                    .checked_add(right_size)
                    .and_then(|size| size.checked_add(1))
                    .ok_or_else(|| deque_error(span))?;
                if left_size != right_size || size != expected {
                    return Err(deque_error(span));
                }
                pending.push(left);
                pending.push(right);
            }
            _ => return Err(deque_error(span)),
        }
    }
    Ok(())
}

/// The largest perfect tree size (`2^k - 1`) that fits in `items`.
fn largest_perfect_size(items: usize) -> usize {
    let mut size = 1;
    while size * 2 < items {
        size = size * 2 + 1;
    }
    size
}

/// A perfect tree whose pop order is `values`.
///
/// `values` has `2^k - 1` items, so the root is the first to pop and the two
/// equal halves are the left and right subtrees. Building it directly costs one
/// visit per item; pushing the same items one at a time costs a spine copy per
/// push.
fn stack_tree_from_values(values: &[Value]) -> Value {
    if values.len() == 1 {
        return stack_tree(values[0].clone());
    }
    let half = values.len() / 2;
    let left = stack_tree_from_values(&values[1..=half]);
    let right = stack_tree_from_values(&values[half + 1..]);
    stack_node(values[0].clone(), left, right, values.len())
}

/// A stack whose pop order is `values`, built in one pass.
///
/// The forest uses the largest perfect tree that fits at each step, so
/// `collections.deque(list)` is linear in the list's length rather than paying
/// a spine copy for every item. The trees are built directly from values this
/// module already holds, so they are trusted for the same reason the `Object`
/// holding them is: Redblue source cannot construct that object, and
/// `deque_parts` therefore does not walk the constructor's trees.
fn stack_from_values(values: &[Value]) -> Value {
    let mut trees = Vec::new();
    let mut rest = values;
    while !rest.is_empty() {
        let size = largest_perfect_size(rest.len());
        let (head, tail) = rest.split_at(size);
        trees.push(stack_tree_from_values(head));
        rest = tail;
    }
    Value::list(trees)
}

/// Pushes `value` onto a stack. Two equal-sized top trees merge into one, so the
/// spine holds O(log n) trees and every node has O(log n) depth. Only the top
/// tree of each spine entry is checked here: a module deque's deeper nodes were
/// checked when it was built, and `deque_parts` already walked a hand-written
/// record all the way down before this runs.
fn stack_cons(span: Span, stack: &Value, value: Value) -> Result<Value> {
    let ValueKind::List(trees) = (stack).kind() else {
        return Err(deque_error(span));
    };
    for tree in trees.iter() {
        stack_tree_node_parts(span, tree)?;
    }
    let mut trees = trees.to_vec();
    if trees.len() >= 2 {
        let first_size = stack_tree_size(span, &trees[0])?;
        let second_size = stack_tree_size(span, &trees[1])?;
        if first_size == second_size {
            let left = trees.remove(0);
            let right = trees.remove(0);
            let size = first_size
                .checked_add(second_size)
                .and_then(|size| size.checked_add(1))
                .ok_or_else(|| deque_error(span))?;
            trees.insert(0, stack_node(value, left, right, size));
            return Ok(Value::list(trees));
        }
    }
    trees.insert(0, stack_tree(value));
    Ok(Value::list(trees))
}

/// Pops the top of a stack, answering `None` when it is empty.
fn stack_uncons(span: Span, stack: &Value) -> Result<Option<(Value, Value)>> {
    let ValueKind::List(trees) = (stack).kind() else {
        return Err(deque_error(span));
    };
    let Some(first) = trees.first() else {
        return Ok(None);
    };
    let parts = stack_tree_node_parts(span, first)?;
    let rest = trees.iter().skip(1).cloned().collect::<Vec<_>>();
    match parts.children {
        None => Ok(Some((parts.value, Value::list(rest)))),
        Some((left, right)) => {
            let mut next = Vec::with_capacity(rest.len() + 2);
            next.push(left);
            next.push(right);
            next.extend(rest);
            Ok(Some((parts.value, Value::list(next))))
        }
    }
}

/// Every value a stack holds, in the order it would pop them.
fn stack_pop_order(span: Span, stack: &Value) -> Result<Vec<Value>> {
    let Some(trees) = stack.as_list() else {
        return Err(deque_error(span));
    };
    let mut values = Vec::new();
    for tree in trees.iter() {
        let size = stack_tree_budget(span, tree)?;
        let total = values
            .len()
            .checked_add(size)
            .ok_or_else(|| deque_error(span))?;
        if total > MAX_DEQUE_ITEMS {
            return Err(deque_budget_error(span, total));
        }
        let mut pending = vec![tree.clone()];
        while let Some(node) = pending.pop() {
            if values.len() == MAX_DEQUE_ITEMS {
                return Err(deque_budget_error(span, MAX_DEQUE_ITEMS + 1));
            }
            let parts = stack_tree_node_parts(span, &node)?;
            values.push(parts.value);
            if let Some((left, right)) = parts.children {
                pending.push(right);
                pending.push(left);
            }
        }
    }
    Ok(values)
}

/// Splits the one non-empty stack across both ends when the other end empties.
///
/// Moving every item across would make alternating pops at opposite ends
/// reverse the whole remaining deque on every other pop, which is quadratic.
/// Keeping roughly half at each end means those pops share the trees they do
/// not touch, and each remaining item is rebuilt only a constant number of
/// times as the two ends shrink together.
fn deque_rebalance(span: Span, stack: &Value, wants_left: bool) -> Result<(Value, Value)> {
    let mut values = stack_pop_order(span, stack)?;
    if wants_left {
        values.reverse();
    }
    let front_count = if wants_left {
        values.len().div_ceil(2)
    } else {
        values.len() / 2
    };
    let (front_values, back_values) = values.split_at(front_count);
    let front = stack_from_values(front_values);
    let mut back_values = back_values.to_vec();
    back_values.reverse();
    let back = stack_from_values(&back_values);
    Ok((front, back))
}

fn deque_pop(value: Value, deque: Value) -> Value {
    let mut fields = Fields::new();
    fields.insert("value".to_string(), value);
    fields.insert("deque".to_string(), deque);
    Value::record(fields)
}

/// Whether `value` claims to be a deque, whether made by the module or written
/// out by hand.
///
/// This is only a shape test: a value that claims to be a deque is handed to
/// [`deque_length`], which runs the same validation every other operation does,
/// so a malformed claim is refused by name rather than treated as an ordinary
/// value.
fn looks_like_deque(value: &Value) -> bool {
    match (value).kind() {
        ValueKind::Object(object) => object.name.as_str() == "deque",
        ValueKind::Record(fields) => {
            matches!((fields.get("kind")).kind(), Some(ValueKind::Text(kind)) if kind.as_str() == "deque")
        }
        _ => false,
    }
}

/// The number of logical items both ends of a deque hold.
///
/// The sizes on the spine roots already describe each tree's logical contents,
/// so a trusted deque is measured without walking its items. A hand-written
/// record still goes through [`deque_parts`], which validates every node before
/// its sizes are trusted; an over-budget or malformed value is refused with the
/// same error its other operations produce.
fn deque_length(span: Span, value: &Value) -> Result<usize> {
    let (front, back) = deque_parts(span, value)?;
    let mut total = 0usize;
    for stack in [&front, &back] {
        let ValueKind::List(trees) = (stack).kind() else {
            return Err(deque_error(span));
        };
        for tree in trees.iter() {
            let size = stack_tree_budget(span, tree)?;
            total = total.checked_add(size).ok_or_else(|| deque_error(span))?;
        }
    }
    Ok(total)
}

/// Standard base64 with the padding rule the language promises: encoding always
/// emits canonical padding, and decoding accepts the same bytes with or without
/// it. `RequireCanonical` would refuse the unpadded form every URL-safe
/// transport uses; `RequireNone` would refuse the padded form every MIME header
/// uses.
const BASE64_ANY_PADDING: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Reads a builtin's text-or-bytes argument as bytes.
///
/// `bytes.from_text` already defines the byte form as a list of whole numbers
/// 0 to 255. Hashing and encoding accept either that list or a text, so
/// `hash.sha256("abc")` and `hash.sha256(bytes.from_text("abc"))` are the same
/// input without adding a second byte type to the language.
fn bytes_argument(span: Span, name: &str, value: Option<&Value>) -> Result<Vec<u8>> {
    let Some(value) = value else {
        return Err(Error::Runtime(
            format!("{name} requires text or a list of byte values"),
            span,
        ));
    };
    match (value).kind() {
        ValueKind::Text(text) => Ok(text.as_bytes().to_vec()),
        ValueKind::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let ValueKind::Number(value) = (item).kind() else {
                    return Err(Error::Runtime(
                        format!(
                            "{name} was given a {} where a byte belongs (item {})",
                            item.type_name(),
                            index + 1
                        ),
                        span,
                    ));
                };
                if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > 255.0 {
                    return Err(Error::Runtime(
                        format!(
                            "{name} was given {value} at item {}, which is not a byte (0 to 255)",
                            index + 1
                        ),
                        span,
                    ));
                }
                out.push(value as u8);
            }
            Ok(out)
        }
        other => Err(Error::Runtime(
            format!(
                "{name} requires text or a list of byte values, got {}",
                other.type_name()
            ),
            span,
        )),
    }
}

/// Decodes strict hexadecimal, naming the first character that is not a digit
/// and the position of an unpaired final digit.
///
/// The `hex` crate would silently stop at a bad character if asked to decode a
/// slice it considered short enough; validating first is what keeps a decoder
/// from turning corrupt input into a shorter byte list.
fn decode_hex(span: Span, text: &str) -> Result<Vec<u8>> {
    let mut digits = 0usize;
    for (position, character) in text.chars().enumerate() {
        if !character.is_ascii_hexdigit() {
            return Err(Error::Runtime(
                format!("hex.decode: invalid hex digit '{character}' at position {position}"),
                span,
            ));
        }
        digits += 1;
    }
    if !digits.is_multiple_of(2) {
        return Err(Error::Runtime(
            format!(
                "hex.decode: odd number of hex digits ({digits}); the last digit at \
                 position {} has no pair, so the input ends at position {digits}",
                digits - 1
            ),
            span,
        ));
    }
    hex::decode(text).map_err(|error| Error::Runtime(format!("hex.decode: {error}"), span))
}

/// The character the original text holds at the byte position a decoder
/// reported, falling back to the raw byte only if that position is not a
/// character boundary. A non-ASCII character must be named as the program wrote
/// it, not as the first byte read through Latin-1.
fn offending_char(text: &str, position: usize, byte: u8) -> char {
    text.get(position..)
        .and_then(|rest| rest.chars().next())
        .unwrap_or(char::from(byte))
}

/// The byte offset of the first character that cannot appear in base64, if any.
///
/// The `base64` crate can report a later byte for an input whose length makes it
/// inspect more than one quantum, so a text with two bad bytes in the same
/// quantum was named at the second one. Scanning first keeps every prefix that
/// shares a bad byte reporting that same first position.
fn first_invalid_base64_byte(text: &str) -> Option<usize> {
    text.char_indices()
        .find(|(_, character)| {
            !(character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '='))
        })
        .map(|(position, _)| position)
}

/// The first padding character that makes the layout invalid, with the reason.
///
/// The `base64` crate reports surplus padding either at the end of the text or
/// at a symbol that is itself legal, so `"aGk=="` used to name position 5 while
/// the extra `=` sits at position 4. Checking the padding shape first keeps the
/// refusal anchored to the character a program has to remove.
fn first_invalid_base64_padding(text: &str) -> Option<(usize, &'static str)> {
    let first_pad = text.find('=')?;
    // A `=` followed by data is not padding at all; name its own position.
    if !text[first_pad..].bytes().all(|byte| byte == b'=') {
        return Some((first_pad, "is followed by data"));
    }
    let padding = text.len() - first_pad;
    let required = match first_pad % 4 {
        0 => 0,
        1 => return Some((first_pad, "cannot complete an incomplete group")),
        2 => 2,
        _ => 1,
    };
    if padding > required {
        return Some((first_pad + required, "is more padding than the group needs"));
    }
    if padding < required {
        return Some((first_pad, "does not finish the last group"));
    }
    None
}

/// Decodes strict base64 in every padding form a transport sends, naming the
/// position of the first byte that made it refuse.
fn decode_base64(span: Span, text: &str) -> Result<Vec<u8>> {
    // An invalid symbol outranks a misplaced `=`: `"aGk=\n"` is refused at the
    // newline, which is where the text first stops being base64.
    if let Some(position) = first_invalid_base64_byte(text) {
        let byte = text.as_bytes()[position];
        return Err(Error::Runtime(
            format!(
                "base64.decode: invalid byte '{}' at position {position}",
                offending_char(text, position, byte)
            ),
            span,
        ));
    }
    if let Some((position, reason)) = first_invalid_base64_padding(text) {
        return Err(Error::Runtime(
            format!("base64.decode: padding '=' at position {position} {reason}"),
            span,
        ));
    }
    BASE64_ANY_PADDING.decode(text).map_err(|error| {
        use base64::DecodeError::{InvalidByte, InvalidLastSymbol, InvalidLength, InvalidPadding};
        let message = match error {
            InvalidByte(position, byte) => {
                let position = first_invalid_base64_byte(text).unwrap_or(position);
                format!(
                    "base64.decode: invalid byte '{}' at position {position}",
                    offending_char(text, position, byte)
                )
            }
            InvalidLastSymbol(position, byte) => format!(
                "base64.decode: invalid final symbol '{}' at position {position}",
                offending_char(text, position, byte)
            ),
            InvalidLength => format!(
                "base64.decode: incomplete base64 group ending at position {}",
                text.len()
            ),
            InvalidPadding => format!(
                "base64.decode: invalid padding at position {}",
                text.rfind('=').unwrap_or(text.len())
            ),
        };
        Error::Runtime(message, span)
    })
}

/// The `bigint` module, bound to [`crate::bigint`].
///
/// Conversion to and from text and numbers is explicit, and arithmetic on a
/// `bigint` is exact because the value itself is arbitrary precision.
fn bigint_builtin(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    let answer = match name {
        "bigint_from_text" => {
            let text = match (args.first()).kind() {
                Some(ValueKind::Text(text)) => text,
                Some(other) => {
                    return Err(Error::Runtime(
                        format!(
                            "bigint.from_text requires text, but was given {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
                None => {
                    return Err(Error::Runtime(
                        "bigint.from_text requires a text argument".to_string(),
                        span,
                    ))
                }
            };
            crate::bigint::BigInt::parse(&text)
                .map(|value| Value::BigInt(Box::new(value)))
                .map_err(|message| {
                    if message == crate::bigint::TOO_LARGE {
                        Error::Limit(LimitKind::BigInt, message, span)
                    } else {
                        Error::Runtime(message, span)
                    }
                })?
        }
        "bigint_from_number" => {
            let number = match (args.first()).kind() {
                Some(ValueKind::Number(number)) => number,
                Some(other) => {
                    return Err(Error::Runtime(
                        format!(
                            "bigint.from_number requires a number, but was given {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
                None => {
                    return Err(Error::Runtime(
                        "bigint.from_number requires a number argument".to_string(),
                        span,
                    ))
                }
            };
            crate::bigint::BigInt::from_f64(number)
                .map(|value| Value::BigInt(Box::new(value)))
                .map_err(|message| Error::Runtime(message, span))?
        }
        "bigint_to_text" => {
            let bigint = bigint_argument(span, "bigint.to_text", args)?;
            Value::Text(bigint.to_string())
        }
        "bigint_to_number" => {
            let bigint = bigint_argument(span, "bigint.to_number", args)?;
            Value::number(bigint.to_f64(), span)?
        }
        "bigint_abs" => {
            let bigint = bigint_argument(span, "bigint.abs", args)?;
            Value::BigInt(Box::new(bigint.abs()))
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

fn bigint_argument(span: Span, name: &str, args: &[Value]) -> Result<crate::bigint::BigInt> {
    match (args.first()).kind() {
        Some(ValueKind::BigInt(bigint)) => Ok((*bigint).clone()),
        Some(other) => Err(Error::Runtime(
            format!(
                "{name} requires a bigint, but was given {}",
                other.type_name()
            ),
            span,
        )),
        None => Err(Error::Runtime(
            format!("{name} requires a bigint argument"),
            span,
        )),
    }
}

/// The `decimal` module, bound to [`crate::decimal`].
///
/// Creation and conversion are named functions rather than implicit coercions:
/// a number and a decimal never mix in arithmetic, and `from_number` is the one
/// place a caller says out loud that it is trading exactness for an `f64`.
fn decimal_builtin(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    let decimal_value = |decimal: crate::decimal::Decimal| Value::Decimal(Box::new(decimal));
    let answer = match name {
        "decimal_from_text" => {
            let text = match (args.first()).kind() {
                Some(ValueKind::Text(text)) => text,
                Some(other) => {
                    return Err(Error::Runtime(
                        format!(
                            "decimal.from_text requires text, but was given {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
                None => {
                    return Err(Error::Runtime(
                        "decimal.from_text requires a text argument".to_string(),
                        span,
                    ))
                }
            };
            crate::decimal::Decimal::parse(&text)
                .map(decimal_value)
                .map_err(|message| Error::Runtime(message, span))?
        }
        "decimal_from_number" => {
            let number = match (args.first()).kind() {
                Some(ValueKind::Number(number)) => number,
                Some(other) => {
                    return Err(Error::Runtime(
                        format!(
                            "decimal.from_number requires a number, but was given {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
                None => {
                    return Err(Error::Runtime(
                        "decimal.from_number requires a number argument".to_string(),
                        span,
                    ))
                }
            };
            crate::decimal::Decimal::from_f64(number)
                .map(decimal_value)
                .map_err(|message| Error::Runtime(message, span))?
        }
        "decimal_to_text" => {
            let decimal = decimal_argument(span, "decimal.to_text", args, 0)?;
            Value::Text(decimal.to_string())
        }
        "decimal_to_number" => {
            let decimal = decimal_argument(span, "decimal.to_number", args, 0)?;
            let number = decimal.to_f64();
            if !number.is_finite() {
                return Err(Error::Runtime(
                    "decimal.to_number: the decimal is too large to hold as a finite number"
                        .to_string(),
                    span,
                ));
            }
            Value::Number(number)
        }
        "decimal_sum" => {
            let items = match (args.first()).kind() {
                Some(ValueKind::List(items)) => items,
                Some(other) => {
                    return Err(Error::Runtime(
                        format!(
                            "decimal.sum requires a list of decimals, but was given {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
                None => {
                    return Err(Error::Runtime(
                        "decimal.sum requires a list of decimals".to_string(),
                        span,
                    ))
                }
            };
            let mut decimals = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let ValueKind::Decimal(decimal) = (item).kind() else {
                    return Err(Error::Runtime(
                        format!(
                            "decimal.sum requires a list of decimals, but item {index} is {}",
                            item.type_name()
                        ),
                        span,
                    ));
                };
                decimals.push((*decimal).clone());
            }
            let total = crate::decimal::Decimal::sum_all(&decimals)
                .map_err(|message| Error::Runtime(message, span))?;
            decimal_value(total)
        }
        "decimal_sub" => {
            let left = decimal_argument(span, "decimal.sub", args, 0)?;
            let right = decimal_argument(span, "decimal.sub", args, 1)?;
            decimal_value(
                left.difference(right)
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_mul" => {
            let left = decimal_argument(span, "decimal.mul", args, 0)?;
            let right = decimal_argument(span, "decimal.mul", args, 1)?;
            decimal_value(
                left.product(right)
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_div" => {
            let left = decimal_argument(span, "decimal.div", args, 0)?;
            let right = decimal_argument(span, "decimal.div", args, 1)?;
            decimal_value(
                left.quotient(right)
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_div_with_mode" => {
            let left = decimal_argument(span, "decimal.div_with_mode", args, 0)?;
            let right = decimal_argument(span, "decimal.div_with_mode", args, 1)?;
            let mode = rounding_mode_argument(span, "decimal.div_with_mode", args, 2)?;
            decimal_value(
                left.divide_with_mode(right, mode)
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_rem" => {
            let left = decimal_argument(span, "decimal.rem", args, 0)?;
            let right = decimal_argument(span, "decimal.rem", args, 1)?;
            decimal_value(
                left.remainder(right)
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_abs" => {
            let decimal = decimal_argument(span, "decimal.abs", args, 0)?;
            decimal_value(
                decimal
                    .absolute()
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_neg" => {
            let decimal = decimal_argument(span, "decimal.neg", args, 0)?;
            decimal_value(
                decimal
                    .negated()
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_cmp" => {
            let left = decimal_argument(span, "decimal.cmp", args, 0)?;
            let right = decimal_argument(span, "decimal.cmp", args, 1)?;
            let ordering = left
                .compare(right)
                .map_err(|message| Error::Runtime(message, span))?;
            let answer = match ordering {
                std::cmp::Ordering::Less => -1.0,
                std::cmp::Ordering::Equal => 0.0,
                std::cmp::Ordering::Greater => 1.0,
            };
            Value::number(answer, span)?
        }
        "decimal_min" | "decimal_max" => {
            let label = if name == "decimal_min" {
                "decimal.min"
            } else {
                "decimal.max"
            };
            let left = decimal_argument(span, label, args, 0)?;
            let right = decimal_argument(span, label, args, 1)?;
            let ordering = left
                .compare(right.clone())
                .map_err(|message| Error::Runtime(message, span))?;
            let chosen = if (name == "decimal_min" && ordering != std::cmp::Ordering::Greater)
                || (name == "decimal_max" && ordering != std::cmp::Ordering::Less)
            {
                left
            } else {
                right
            };
            decimal_value(chosen)
        }
        "decimal_round" => {
            let decimal = decimal_argument(span, "decimal.round", args, 0)?;
            let (places, mode) = round_arguments(span, "decimal.round", args)?;
            decimal_value(
                decimal
                    .rounded_with_mode(places, mode)
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_floor" => {
            let decimal = decimal_argument(span, "decimal.floor", args, 0)?;
            decimal_value(
                decimal
                    .floor()
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_ceil" => {
            let decimal = decimal_argument(span, "decimal.ceil", args, 0)?;
            decimal_value(
                decimal
                    .ceil()
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        "decimal_quantize" => {
            let decimal = decimal_argument(span, "decimal.quantize", args, 0)?;
            let (places, mode) = quantize_arguments(span, args)?;
            decimal_value(
                decimal
                    .quantized_with_mode(places, mode)
                    .map_err(|message| Error::Runtime(message, span))?,
            )
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

fn decimal_argument(
    span: Span,
    name: &str,
    args: &[Value],
    index: usize,
) -> Result<crate::decimal::Decimal> {
    match args.get(index).map(|value| value.kind()) {
        Some(ValueKind::Decimal(decimal)) => Ok((*decimal).clone()),
        Some(other) => Err(Error::Runtime(
            format!(
                "{name} requires a decimal, but was given {}",
                other.type_name()
            ),
            span,
        )),
        None => Err(Error::Runtime(
            format!("{name} requires a decimal argument"),
            span,
        )),
    }
}

fn rounding_mode_argument(
    span: Span,
    name: &str,
    args: &[Value],
    index: usize,
) -> std::result::Result<crate::decimal::RoundingMode, Error> {
    match args.get(index).map(|value| value.kind()) {
        Some(ValueKind::Text(text)) => {
            crate::decimal::RoundingMode::parse(text.as_str())
                .map_err(|message| Error::Runtime(format!("{name}: {message}"), span))
        }
        Some(other) => Err(Error::Runtime(
            format!(
                "{name} requires a rounding mode as text, but was given {}",
                other.type_name()
            ),
            span,
        )),
        None => Err(Error::Runtime(
            format!(
                "{name} requires a rounding mode (half_even, half_up, half_down, down, up, floor or ceil)"
            ),
            span,
        )),
    }
}

fn decimal_places_argument(
    span: Span,
    name: &str,
    value: &Value,
) -> std::result::Result<u32, Error> {
    let number = match Some(value).kind() {
        Some(ValueKind::Number(number)) => number,
        Some(other) => {
            return Err(Error::Runtime(
                format!(
                    "{name} requires a whole number of places, but was given {}",
                    other.type_name()
                ),
                span,
            ))
        }
        None => {
            return Err(Error::Runtime(
                format!("{name} requires a whole number of places"),
                span,
            ))
        }
    };
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(Error::Runtime(
            format!("{name} requires a whole number of places, but was given {number}"),
            span,
        ));
    }
    if number < 0.0 {
        return Err(Error::Runtime(
            format!(
                "{name} requires a whole number of places from 0 upward, but was given {number}"
            ),
            span,
        ));
    }
    if number > f64::from(crate::decimal::MAX_PRECISION) {
        return Err(Error::Runtime(
            format!(
                "{name}: a decimal can have at most {} places after the point, but this one has {number}",
                crate::decimal::MAX_PRECISION
            ),
            span,
        ));
    }
    Ok(number as u32)
}

fn round_arguments(
    span: Span,
    name: &str,
    args: &[Value],
) -> std::result::Result<(u32, crate::decimal::RoundingMode), Error> {
    match args.get(1) {
        None => Ok((0, crate::decimal::RoundingMode::HalfUp)),
        Some(value) if matches!(value.kind(), ValueKind::Text(_)) => {
            if args.get(2).is_some() {
                return Err(Error::Runtime(
                    format!(
                        "{name}: a rounding mode as the second argument rounds to zero places and takes no third argument"
                    ),
                    span,
                ));
            }
            Ok((0, rounding_mode_argument(span, name, args, 1)?))
        }
        Some(value) => {
            let places = decimal_places_argument(span, name, value)?;
            let mode = if args.get(2).is_some() {
                rounding_mode_argument(span, name, args, 2)?
            } else {
                crate::decimal::RoundingMode::HalfUp
            };
            Ok((places, mode))
        }
    }
}

fn quantize_arguments(
    span: Span,
    args: &[Value],
) -> std::result::Result<(u32, crate::decimal::RoundingMode), Error> {
    let name = "decimal.quantize";
    match args.get(1) {
        None => Err(Error::Runtime(
            "decimal.quantize requires a whole number of places".to_string(),
            span,
        )),
        Some(value) => {
            let places = decimal_places_argument(span, name, value)?;
            let mode = if args.get(2).is_some() {
                rounding_mode_argument(span, name, args, 2)?
            } else {
                crate::decimal::RoundingMode::HalfUp
            };
            Ok((places, mode))
        }
    }
}

/// The exclusive ceiling of a `u64` that a Redblue number can hold.
///
/// `2^64` is exact as an `f64`, so it bounds the domain of whole numbers below
/// it; `2^64 - 1` is not representable as an `f64` (it rounds up to `2^64`), so
/// the largest value a program can write is `2^64 - 2048` =
/// `18_446_744_073_709_549_568`.
const BYTES_U64_CEILING: f64 = 18_446_744_073_709_551_616.0;

/// Whether a `u64` word survives the round trip through an `f64` exactly.
///
/// Every whole `f64` below `2^64` is an exact integer, but not every `u64`
/// below `2^64` is an `f64`: above `2^53` only words whose low bits are zero
/// survive the round trip. `u64::MAX` rounds up to `2^64` and the saturating
/// cast would map that back to `u64::MAX`, so the ceiling is checked first.
fn bytes_u64_is_exact(raw: u64) -> bool {
    let value = raw as f64;
    value < BYTES_U64_CEILING && value as u64 == raw
}

/// The largest buffer `bytes.create` will answer, in entries.
///
/// A size is a length a program chooses, and a length with no ceiling is an
/// allocation a program can be talked into by its input. The cap is sized by
/// the memory it commits rather than by a round count: a [`Value`] is one
/// eight-byte handle (see [`crate::value`]), `bytes.create` builds its zeros
/// from one shared handle, and `1_048_576` entries is eight mebibytes of list
/// storage — the `const` assertion below refuses a build on which that
/// arithmetic stops holding. A megabyte of packet is a megabyte of file, so a
/// buffer that needs more is a program that wants `files`, not a buffer.
const BYTES_MAX_BUFFER: u64 = 1_048_576;

/// The memory `bytes.create` may commit for one buffer, in bytes.
///
/// The ceiling is checked at compile time: a `Value` is a pointer-sized handle
/// and all the zeros share one handle, so `BYTES_MAX_BUFFER` entries are
/// `size_of::<Value>() * BYTES_MAX_BUFFER` bytes of `Vec` storage, never the
/// width of the widest payload behind the pointer.
const BYTES_MAX_BUFFER_MEMORY: usize = 8 * 1024 * 1024;
const _: () =
    assert!(std::mem::size_of::<Value>() * BYTES_MAX_BUFFER as usize <= BYTES_MAX_BUFFER_MEMORY);

/// One element of a byte list, as the byte it spells.
///
/// A value that is not a byte has no bits to pack, and casting it would put a
/// wrapped zero in the buffer instead of a message on the screen: 256, -1 and
/// 1.5 are refused rather than truncated, and so is a text or a non-finite
/// number (a host embedding Redblue can build one through the public `Value`,
/// even though no source literal spells it).
fn bytes_byte(span: Span, call: &str, item: &Value) -> Result<u8> {
    let ValueKind::Number(number) = item.kind() else {
        return Err(Error::Runtime(
            format!(
                "{call} was given a {} where a byte belongs",
                item.type_name()
            ),
            span,
        ));
    };
    if !number.is_finite() || number.fract() != 0.0 || number < 0.0 || number > 255.0 {
        return Err(Error::Runtime(
            format!("{call} was given {number}, which is not a byte (0 to 255)"),
            span,
        ));
    }
    Ok(number as u8)
}

/// The byte list a `bytes` call was handed, refused by name when it is not one.
///
/// The check is the same one `bytes.write` makes, for the same reason: a value
/// that is not a byte has no bits to pack, and casting it would put a wrapped
/// zero in the buffer instead of a message on the screen.
///
/// The slice is borrowed, not copied: a read of one word out of a large buffer
/// must not copy the whole buffer into a fresh `Vec<u8>` to look at eight
/// bytes. Every element is still validated, because a "byte list" with a text
/// or a 999 in it is not a buffer whatever offset the call asks for, but the
/// validation only borrows.
fn bytes_buffer<'a>(span: Span, call: &str, value: Option<&'a Value>) -> Result<&'a [Value]> {
    let Some(ValueKind::List(items)) = value.and_then(Value::kind_ref) else {
        return Err(Error::Runtime(format!("{call} requires a byte list"), span));
    };
    for item in items.iter() {
        bytes_byte(span, call, item)?;
    }
    Ok(items.as_slice())
}

/// The offset a `bytes` call was handed, refused by name when it is not a
/// whole number. The bound against the buffer's length is the caller's, because
/// only the caller knows the width it is about to read.
fn bytes_offset(span: Span, call: &str, value: Option<&Value>) -> Result<usize> {
    match value.map(Value::kind) {
        Some(ValueKind::Number(number))
            if number.is_finite() && number.fract() == 0.0 && number >= 0.0 =>
        {
            Ok(number as usize)
        }
        Some(ValueKind::Number(number)) => Err(Error::Runtime(
            format!("{call} needs a whole number offset of 0 or more, and was given {number}"),
            span,
        )),
        Some(other) => Err(Error::Runtime(
            format!(
                "{call} needs a whole number offset, and was given a {}",
                other.type_name()
            ),
            span,
        )),
        None => Err(Error::Runtime(
            format!("{call} needs a whole number offset"),
            span,
        )),
    }
}

/// The value a `bytes.write_u<width>` call was handed, as the bits it writes.
///
/// Each width has its own ceiling, and the ceiling is the value rather than a
/// cast: `bytes.write_u16_le(b, 0, 65536)` is a refusal that names the range, not
/// a zero written into two bytes. The 64-bit ceiling is the largest whole `f64`
/// below `2^64`; the literal `18446744073709551615` rounds to `2^64` and is
/// refused, so the inclusive maximum is `2^64 - 2048`.
fn bytes_write_value(span: Span, call: &str, width: usize, value: Option<&Value>) -> Result<u64> {
    // The exclusive ceiling as a number, and the inclusive ceiling as a reader
    // writes it: `2^64` is a whole number an `f64` holds, so the last value
    // below it is `2^64 - 2048`, not `2^64 - 1`, which parses to `2^64`.
    let (limit, named): (f64, &str) = match width {
        1 => (256.0, "255"),
        2 => (65536.0, "65535"),
        4 => (4_294_967_296.0, "4294967295"),
        _ => (BYTES_U64_CEILING, "18446744073709549568"),
    };
    let Some(ValueKind::Number(number)) = value.map(Value::kind) else {
        let given = match value {
            Some(value) => format!("a {}", value.type_name()),
            None => "nothing".to_string(),
        };
        return Err(Error::Runtime(
            format!("{call} takes a whole number from 0 to {named}, and was given {given}"),
            span,
        ));
    };
    if !number.is_finite() || number.fract() != 0.0 || number < 0.0 || number >= limit {
        return Err(Error::Runtime(
            format!("{call} takes a whole number from 0 to {named}, and {number} is not one"),
            span,
        ));
    }
    // Exact for every whole `f64` below `2^64`: the conversion cannot round a
    // value the check above has already admitted.
    Ok(number as u64)
}

/// `bytes.create`, answering a zero-filled byte list after the size check.
fn bytes_create(span: Span, args: &[Value]) -> Result<Value> {
    // The arity check is the same slice pattern the read and write calls take,
    // so the size below is non-optional by construction and there is no
    // unreachable "no argument" arm to leave untested.
    let [size_value] = args else {
        return Err(Error::Runtime(
            format!(
                "bytes.create takes 1 argument (a size), and was given {}",
                args.len()
            ),
            span,
        ));
    };
    let size = match size_value.kind() {
        ValueKind::Number(number)
            if number.is_finite()
                && number.fract() == 0.0
                && number >= 0.0
                && number <= BYTES_MAX_BUFFER as f64 =>
        {
            number as usize
        }
        ValueKind::Number(number) => {
            return Err(Error::Runtime(
                format!(
                    "bytes.create needs a whole number size from 0 to {BYTES_MAX_BUFFER}, \
                     and {number} is not one"
                ),
                span,
            ))
        }
        other => {
            return Err(Error::Runtime(
                format!(
                    "bytes.create needs a whole number size from 0 to {BYTES_MAX_BUFFER}, \
                     and was given a {}",
                    other.type_name()
                ),
                span,
            ))
        }
    };
    // One zero `Value` handle is built and the vector clones that handle
    // `size` times, so the entries share one payload and the whole buffer is
    // `size_of::<Value>() * size` bytes — bounded by the cap above.
    Ok(Value::list(vec![Value::Number(0.0); size]))
}

/// The byte list, offset and end offset a `bytes.read_*` or `bytes.write_*`
/// call asks for, after arity, type and bounds checks.
fn bytes_call_bounds<'a>(
    span: Span,
    call: &str,
    args: &'a [Value],
    wanted: usize,
    width: usize,
) -> Result<(&'a [Value], usize, usize)> {
    if args.len() != wanted {
        return Err(Error::Runtime(
            format!(
                "{call} takes {wanted} arguments, and was given {}",
                args.len()
            ),
            span,
        ));
    }
    let bytes = bytes_buffer(span, call, args.first())?;
    let offset = bytes_offset(span, call, args.get(1))?;
    let end = offset.checked_add(width).ok_or_else(|| {
        Error::Runtime(
            format!(
                "{call} was asked for bytes {offset} to {} of a {} byte buffer, which is out of bounds",
                offset.saturating_add(width - 1),
                bytes.len()
            ),
            span,
        )
    })?;
    if end > bytes.len() {
        return Err(Error::Runtime(
            format!(
                "{call} was asked for bytes {offset} to {} of a {} byte buffer, which is out of bounds",
                offset.saturating_add(width - 1),
                bytes.len()
            ),
            span,
        ));
    }
    Ok((bytes, offset, end))
}

/// `bytes.read_<width>_<order>`: one unsigned word out of the buffer.
fn bytes_read(span: Span, call: &str, width: usize, little: bool, args: &[Value]) -> Result<Value> {
    let (bytes, offset, end) = bytes_call_bounds(span, call, args, 2, width)?;
    // The window is read out of the borrowed list, so a read allocates nothing
    // but the eight-byte word it answers.
    let mut chunk = [0u8; 8];
    for (slot, item) in chunk[..width].iter_mut().zip(&bytes[offset..end]) {
        *slot = bytes_byte(span, call, item)?;
    }
    let mut word = [0u8; 8];
    let raw = if little {
        // The bytes are the low end of the word, so they go first.
        word[..width].copy_from_slice(&chunk[..width]);
        u64::from_le_bytes(word)
    } else {
        word[8 - width..].copy_from_slice(&chunk[..width]);
        u64::from_be_bytes(word)
    };
    if !bytes_u64_is_exact(raw) {
        return Err(Error::Runtime(
            format!(
                "{call} read {raw}, which a Redblue number cannot hold exactly; \
                 answering the nearest one would not be the word in the buffer"
            ),
            span,
        ));
    }
    Ok(Value::Number(raw as f64))
}

/// `bytes.write_<width>_<order>`: a new byte list with one word replaced.
fn bytes_write(
    span: Span,
    call: &str,
    width: usize,
    little: bool,
    args: &[Value],
) -> Result<Value> {
    let (bytes, offset, end) = bytes_call_bounds(span, call, args, 3, width)?;
    let value = bytes_write_value(span, call, width, args.get(2))?;
    // Little endian keeps the low bytes first, which are the first `width`
    // bytes of the eight the number widens to; big endian keeps the last.
    let encoded = if little {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    };
    let start = if little { 0 } else { 8 - width };
    // A list is immutable, so a write answers a new one: the untouched handles
    // are cloned (a refcount bump each) and only the word's slots are rebuilt.
    let mut items = bytes.to_vec();
    for (slot, byte) in items[offset..end]
        .iter_mut()
        .zip(&encoded[start..start + width])
    {
        *slot = Value::Number(f64::from(*byte));
    }
    Ok(Value::list(items))
}

/// [`builtin`] for a caller that owns its arguments, so a list transformation
/// can rewrite the buffer it was handed instead of copying it first.
///
/// [`builtin`] takes a `&[Value]`, and a borrow is exactly what makes Perceus
/// reuse impossible: the caller keeps a handle for the length of the call, so
/// the list is shared with it and every transformation has to copy. A bytecode
/// `CALL` pops its arguments into an owned vector, so it can hand the handles
/// over. Only the four names whose answer is the transformed list are answered
/// here; the capability guard and the module sub-dispatchers run first, and
/// exactly once — [`builtin_dispatched`] is the fallback rather than
/// [`builtin`], so a refused shape does not pass the sandbox and all four
/// sub-dispatchers a second time — and every argument shape the four names
/// refuse — a wrong arity, a non-list, a count that is not a number of items —
/// falls through to that shared dispatch with its arguments intact, so the
/// refusal wording is the one definition the borrowed path gives.
pub fn builtin_owned(span: Span, name: &str, args: &mut Vec<Value>) -> Result<Option<Value>> {
    if !matches!(name, "push" | "reverse" | "take" | "skip") {
        return Ok(None);
    }
    // The capability sandbox and the module sub-dispatchers run before the
    // four fast-path answers, exactly as they do in [`builtin`]. Otherwise a
    // sandboxed call or a future `matrix.reverse` / `statistics.take` could be
    // shadowed by the owned path without the guard noticing.
    crate::capability::guard(name, args.as_slice(), span)?;
    if let Some(value) = crate::statistics::builtin(span, name, args.as_slice())? {
        return Ok(Some(value));
    }
    if let Some(value) = decimal_builtin(span, name, args.as_slice())? {
        return Ok(Some(value));
    }
    if let Some(value) = bigint_builtin(span, name, args.as_slice())? {
        return Ok(Some(value));
    }
    if let Some(value) = crate::matrix::builtin(span, name, args.as_slice())? {
        return Ok(Some(value));
    }
    match name {
        "push" => {
            if args.len() >= 2 && args[0].as_list().is_some() {
                // Taking the handles out of the vector rather than replacing
                // them with a placeholder is what keeps the reuse allocation
                // free: a placeholder `Value` is a fresh node of its own. The
                // kind was checked above, so `into_list` cannot answer `None`.
                let list = args.remove(0);
                let value = args.remove(0);
                let items = list
                    .into_list()
                    .expect("push checked that its first argument is a list");
                return Ok(Some(Value::List(items.into_pushed(value))));
            }
        }
        "reverse" => {
            if args.len() == 1 && args[0].as_list().is_some() {
                let list = args.remove(0);
                let items = list
                    .into_list()
                    .expect("reverse checked that its argument is a list");
                return Ok(Some(Value::List(items.into_reversed())));
            }
        }
        _ => {
            // Read the two arguments without retaining cloned kinds: a cloned
            // list kind keeps a strong handle to the buffer alive, which would
            // force `make_mut` to copy instead of reusing a unique buffer.
            let count = match (args.first(), args.get(1)) {
                (Some(first), Some(second)) if first.as_list().is_some() => second.as_number(),
                _ => None,
            };
            if let Some(count) = count {
                // The count is validated before the list is taken, so a refused
                // count leaves the arguments as they were for the refusal
                // [`builtin_dispatched`] gives below.
                let count = iteration_count(name, count, span)?;
                let list = args.remove(0);
                let items = list
                    .into_list()
                    .expect("take and skip checked that their first argument is a list");
                let items = if name == "take" {
                    items.into_taken(count)
                } else {
                    items.into_skipped(count)
                };
                return Ok(Some(Value::List(items)));
            }
        }
    }
    builtin_dispatched(span, name, args)
}

/// Every function that is not a user-defined one, in the one place both VMs
/// reach for.
///
/// `Ok(None)` says the name is not a builtin, which is how the caller knows to
/// look for a user declaration. This lives here rather than in either VM so
/// that a bytecode `CALL` and a tree-walked call cannot drift apart: there is
/// one implementation and both answer from it.
pub fn builtin(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    // The capability sandbox is enforced here, at the one dispatch point both
    // engines call, so a builtin that reads, writes or reaches the network is
    // covered without a second table the VM could disagree with.
    crate::capability::guard(name, args, span)?;
    if let Some(value) = crate::statistics::builtin(span, name, args)? {
        return Ok(Some(value));
    }
    if let Some(value) = decimal_builtin(span, name, args)? {
        return Ok(Some(value));
    }
    if let Some(value) = bigint_builtin(span, name, args)? {
        return Ok(Some(value));
    }
    if let Some(value) = crate::matrix::builtin(span, name, args)? {
        return Ok(Some(value));
    }
    builtin_dispatched(span, name, args)
}

/// [`builtin`] after the capability guard and the module sub-dispatchers.
///
/// The guard and the four sub-dispatchers run exactly once per call — in
/// [`builtin`], or in [`builtin_owned`] — and both entry points then answer
/// from this one definition of every builtin. Splitting the dispatch out is
/// what lets the owned path take its four fast paths *after* the guard instead
/// of calling the whole borrowed entry point again for every shape it
/// declines: a refusal would otherwise pass the sandbox and all four
/// sub-dispatchers twice, which would double any observable effect the guard
/// has.
fn builtin_dispatched(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    match name {
        "say" => {
            if let Some(arg) = args.first() {
                // Through the one boundary every program's bytes leave by, as
                // `say` the statement does. A `println!` here would put
                // `say("hi")` on stdout while `say "hi"` went to the playground's
                // capture, and the byte-identical promise is exactly that the two
                // spellings of the same thing print the same thing.
                crate::wasm::emit(&format!("{}\n", arg));
                Ok(Some(Value::Nothing()))
            } else {
                Err(Error::Runtime("say requires an argument".to_string(), span))
            }
        }
        // A record is Redblue's only map type, so it has to be enumerable:
        // `keys` and `values` answer the fields in insertion order. The field
        // storage is an `IndexMap`, which is what makes that order the source
        // order rather than a hash order. Anything that is not a record is
        // refused by name and by the type it was handed, the same way `length`
        // refuses what it cannot measure.
        "keys" | "values" => match args.first() {
            Some(value) => value.with_kind(|kind| match kind {
                ValueKind::Record(fields) if name == "keys" => Ok(Some(Value::list(
                    fields.keys().cloned().map(Value::Text).collect(),
                ))),
                ValueKind::Record(fields) => {
                    Ok(Some(Value::list(fields.values().cloned().collect())))
                }
                other => Err(Error::Runtime(
                    format!("{name} requires a record, not a {}", other.type_name()),
                    span,
                )),
            }),
            None => Err(Error::Runtime(format!("{name} requires a record"), span)),
        },
        "length" | "len" => {
            let Some(value) = args.first() else {
                return Err(Error::Runtime(
                    "length requires a list or text".to_string(),
                    span,
                ));
            };
            if let Some(items) = value.as_list() {
                Ok(Some(Value::Number(items.len() as f64)))
            } else if let Some(s) = value.as_text() {
                // Characters, not bytes. `s.len()` is the length of the
                // `String` as UTF-8, so every text outside ASCII answered two,
                // three or four times its real length: `length("日本")` said 6
                // for two characters and `length("é")` said 2 for one. README
                // promises "Text is fully Unicode", so the one measurement a
                // program can make about its own text was wrong for every
                // non-ASCII string and carried a plausible-looking number.
                //
                // A character here is one Unicode scalar value — what Rust's
                // `char` is — not one user-perceived glyph. `e` + U+0301 is two
                // characters and one glyph, and answering 1 would mean
                // segmenting grapheme clusters, which is a different
                // measurement under a different name. A program that wants the
                // bytes writes `length(bytes.from_text(s))`, which answers 6
                // for `"héllo"` because a byte is a byte.
                //
                // This is the only implementation of `length` over text:
                // `stdlib::builtin_function` had a second arm that no caller
                // reached, and it is deleted. `tests/text_length_characters_test.rs`
                // pins that there is one.
                Ok(Some(Value::Number(s.chars().count() as f64)))
            } else if looks_like_deque(value) {
                let length = deque_length(span, value)?;
                Ok(Some(Value::Number(length as f64)))
            } else {
                Err(Error::Runtime(
                    "length requires a list or text".to_string(),
                    span,
                ))
            }
        }
        // -- iteration helpers -------------------------------------------------
        //
        // Every one of these returns a new list rather than an iterator.
        // Redblue has no iterator value, so a helper that wanted to be lazy
        // would have nothing to hand back; SPEC.md § Iteration helpers states
        // that for the reader rather than leaving it to be discovered.
        //
        // `chain` takes any number of lists, so joining three or more needs no
        // nesting and joining none is the empty list.
        "chain" => {
            let mut items = Vec::new();
            for arg in args {
                match arg.kind_ref() {
                    Some(ValueKind::List(list)) => items.extend(list.iter().cloned()),
                    _ => {
                        return Err(Error::Runtime("chain requires lists".to_string(), span));
                    }
                }
            }
            Ok(Some(Value::list(items)))
        }
        "zip" => {
            let mut lists: Vec<&[Value]> = Vec::with_capacity(args.len());
            for arg in args {
                match arg.kind_ref() {
                    Some(ValueKind::List(items)) => lists.push(items.as_slice()),
                    _ => return Err(Error::Runtime("zip requires lists".to_string(), span)),
                }
            }
            if lists.len() < 2 {
                return Err(Error::Runtime(
                    "zip requires at least two lists".to_string(),
                    span,
                ));
            }
            // The answer is as long as the shortest input, so a row never
            // reaches past any list it draws from.
            let shortest = lists.iter().map(|list| list.len()).min().unwrap_or(0);
            let rows = (0..shortest)
                .map(|index| Value::list(lists.iter().map(|list| list[index].clone()).collect()))
                .collect();
            Ok(Some(Value::list(rows)))
        }
        "enumerate" => match Value::kinds(args).as_slice() {
            [ValueKind::List(items)] => {
                let indexed = items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        Value::list(vec![Value::Number(index as f64), item.clone()])
                    })
                    .collect();
                Ok(Some(Value::list(indexed)))
            }
            _ => Err(Error::Runtime(
                "enumerate requires one list".to_string(),
                span,
            )),
        },
        "product" => match Value::kinds(args).as_slice() {
            [ValueKind::List(left), ValueKind::List(right)] => {
                let count = match left.len().checked_mul(right.len()) {
                    Some(count) if count <= MAX_PRODUCT_ITEMS => count,
                    _ => {
                        return Err(Error::Limit(
                            LimitKind::Product,
                            format!(
                                "product materialises at most {MAX_PRODUCT_ITEMS} pairs; \
                                 {} items times {} items is past that limit",
                                left.len(),
                                right.len()
                            ),
                            span,
                        ))
                    }
                };
                let mut pairs = Vec::with_capacity(count);
                for a in left.iter() {
                    for b in right.iter() {
                        pairs.push(Value::list(vec![a.clone(), b.clone()]));
                    }
                }
                Ok(Some(Value::list(pairs)))
            }
            _ => Err(Error::Runtime(
                "product requires two lists".to_string(),
                span,
            )),
        },
        // Groups are kept in the order their key first appeared, and a key is
        // matched with `Value`'s equality, so two equal records or lists share
        // one group rather than two. A group is a record — `key` and `items` —
        // so a caller can reach either half by name. The index maps a hash to
        // the groups that share it, so grouping is linear rather than comparing
        // each item with every earlier key; a collision is resolved by the same
        // equality a linear scan used.
        "groupby" => match Value::kinds(args).as_slice() {
            [ValueKind::List(items)] => {
                let mut groups: Vec<(Value, Vec<Value>)> = Vec::new();
                let mut index: HashMap<u64, Vec<usize>> = HashMap::new();
                for item in items.iter() {
                    let hash = group_value_hash(item)
                        .map_err(|message| Error::Runtime(message.to_string(), span))?;
                    let existing = index.get(&hash).and_then(|candidates| {
                        candidates
                            .iter()
                            .copied()
                            .find(|&candidate| groups[candidate].0 == *item)
                    });
                    match existing {
                        Some(candidate) => groups[candidate].1.push(item.clone()),
                        None => {
                            let candidate = groups.len();
                            index.entry(hash).or_default().push(candidate);
                            groups.push((item.clone(), vec![item.clone()]));
                        }
                    }
                }
                let records = groups
                    .into_iter()
                    .map(|(key, items)| {
                        let mut fields = crate::value::Fields::new();
                        fields.insert("key".to_string(), key);
                        fields.insert("items".to_string(), Value::list(items));
                        Value::record(fields)
                    })
                    .collect();
                Ok(Some(Value::list(records)))
            }
            _ => Err(Error::Runtime(
                "groupby requires one list".to_string(),
                span,
            )),
        },
        "take" => match Value::kinds(args).as_slice() {
            [ValueKind::List(items), ValueKind::Number(count)] => {
                let count = iteration_count("take", *count, span)?;
                Ok(Some(Value::list(
                    items.iter().take(count).cloned().collect(),
                )))
            }
            _ => Err(Error::Runtime(
                "take requires a list and a number".to_string(),
                span,
            )),
        },
        "skip" => match Value::kinds(args).as_slice() {
            [ValueKind::List(items), ValueKind::Number(count)] => {
                let count = iteration_count("skip", *count, span)?;
                Ok(Some(Value::list(
                    items.iter().skip(count).cloned().collect(),
                )))
            }
            _ => Err(Error::Runtime(
                "skip requires a list and a number".to_string(),
                span,
            )),
        },
        // `sort` is stable, and a field name is the one-argument key selector:
        // records that share a field value keep their input order. The list is
        // copied, because Redblue lists are values and a sort returns a new one.
        "sort" => match Value::kinds(args).as_slice() {
            [ValueKind::List(items)] => sorted_list(span, items, None).map(Some),
            [ValueKind::List(items), ValueKind::Text(field)] => {
                sorted_list(span, items, Some(field)).map(Some)
            }
            [ValueKind::List(_), other] => Err(Error::Runtime(
                format!(
                    "sort with a field requires a field name, but was given a {}",
                    other.type_name()
                ),
                span,
            )),
            _ => Err(Error::Runtime(
                "sort requires a list and an optional field name".to_string(),
                span,
            )),
        },
        "reverse" => match Value::kinds(args).as_slice() {
            [ValueKind::List(items)] => {
                Ok(Some(Value::list(items.iter().rev().cloned().collect())))
            }
            _ => Err(Error::Runtime(
                "reverse requires one list".to_string(),
                span,
            )),
        },
        // -- collections -------------------------------------------------------
        //
        // A Counter is a record `{counts: [[key, count], ...], missing: 0}`.
        // The pairs are in first-appearance order, so `most_common` can sort
        // them stably by count and a tie keeps the order its key first appeared
        // in. The missing value is written into the record rather than assumed,
        // so `collections.count` answers the record's own documented default.
        "collections_counter" => match Value::kinds(args).as_slice() {
            [ValueKind::List(items)] => {
                let mut counts: Vec<(Value, f64)> = Vec::new();
                let mut index: HashMap<u64, Vec<usize>> = HashMap::new();
                for item in items.iter() {
                    let hash = group_value_hash(item)
                        .map_err(|message| Error::Runtime(message.to_string(), span))?;
                    let existing = index.get(&hash).and_then(|candidates| {
                        candidates
                            .iter()
                            .copied()
                            .find(|&candidate| counts[candidate].0 == *item)
                    });
                    match existing {
                        Some(candidate) => counts[candidate].1 += 1.0,
                        None => {
                            let candidate = counts.len();
                            index.entry(hash).or_default().push(candidate);
                            counts.push((item.clone(), 1.0));
                        }
                    }
                }
                let pairs = counts
                    .into_iter()
                    .map(|(key, count)| (key, Value::Number(count)))
                    .collect();
                Ok(Some(counter_value(pairs)))
            }
            _ => Err(Error::Runtime(
                "collections.counter requires one list".to_string(),
                span,
            )),
        },
        "collections_count" => match args {
            [counter, key] => {
                let (pairs, missing) = counter_parts(span, counter)?;
                let found = pairs
                    .into_iter()
                    .find(|(candidate, _)| candidate == key)
                    .map(|(_, count)| count);
                Ok(Some(found.unwrap_or(missing)))
            }
            _ => Err(Error::Runtime(
                "collections.count requires a counter and a key".to_string(),
                span,
            )),
        },
        "collections_most_common" => match args {
            [counter] => {
                let (pairs, _) = counter_parts(span, counter)?;
                let mut ordered: Vec<(Value, f64)> = pairs
                    .into_iter()
                    .map(|(key, count)| counter_number(span, &count).map(|count| (key, count)))
                    .collect::<Result<_>>()?;
                // A stable sort, so equal counts keep the order their keys first
                // appeared in the counter rather than an order that depends on
                // the sort implementation.
                ordered.sort_by(|left, right| {
                    right
                        .1
                        .partial_cmp(&left.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let answer = ordered
                    .into_iter()
                    .map(|(key, count)| Value::list(vec![key, Value::Number(count)]))
                    .collect();
                Ok(Some(Value::list(answer)))
            }
            _ => Err(Error::Runtime(
                "collections.most_common requires one counter".to_string(),
                span,
            )),
        },
        // A defaultdict is a record `{entries: [[key, value], ...], factory}`.
        // Redblue values are copied, so the factory is a *value*: every entry
        // the first read creates is a copy of it. That is written down in
        // SPEC.md rather than left to be discovered.
        "collections_defaultdict" => match args {
            [factory] => {
                let mut fields = Fields::new();
                fields.insert("entries".to_string(), Value::list(Vec::new()));
                fields.insert("factory".to_string(), factory.clone());
                Ok(Some(Value::record(fields)))
            }
            _ => Err(Error::Runtime(
                "collections.defaultdict requires one factory value".to_string(),
                span,
            )),
        },
        "collections_get" => match args {
            [dictionary, key] => {
                let (pairs, factory) = defaultdict_parts(span, dictionary)?;
                if let Some((_, value)) = pairs.iter().find(|(candidate, _)| candidate == key) {
                    return Ok(Some(defaultdict_answer(value.clone(), dictionary.clone())));
                }
                let value = factory.clone();
                let mut updated = pairs;
                updated.push((key.clone(), value.clone()));
                Ok(Some(defaultdict_answer(
                    value,
                    defaultdict_value(updated, factory),
                )))
            }
            _ => Err(Error::Runtime(
                "collections.get requires a defaultdict and a key".to_string(),
                span,
            )),
        },
        "collections_put" => match args {
            [dictionary, key, value] => {
                let (mut pairs, factory) = defaultdict_parts(span, dictionary)?;
                match pairs.iter_mut().find(|(candidate, _)| candidate == key) {
                    Some((_, entry)) => *entry = value.clone(),
                    None => pairs.push((key.clone(), value.clone())),
                }
                Ok(Some(defaultdict_value(pairs, factory)))
            }
            _ => Err(Error::Runtime(
                "collections.put requires a defaultdict, a key and a value".to_string(),
                span,
            )),
        },
        // A deque is an opaque object holding two persistent stacks, `front`
        // and `back`. The front stack holds its items in reverse. Each stack is
        // a spine of complete binary trees, so the structural change for a push
        // or pop touches O(log n) nodes instead of rebuilding an n-deep chain of
        // `{value, next}` records. Because source cannot build the object, its
        // trees are trusted after construction; a hand-written record with the
        // same fields is validated all the way down before use instead.
        // Reversing one side into the other when it empties reads that side's
        // pop order once and builds the other side in one pass, so it is linear
        // in the side's length and amortised over the pops that emptied it.
        "collections_deque" => match Value::kinds(args).as_slice() {
            [] => Ok(Some(deque_value(
                Value::list(Vec::new()),
                Value::list(Vec::new()),
            ))),
            [ValueKind::List(items)] => {
                if items.len() > MAX_DEQUE_ITEMS {
                    return Err(deque_budget_error(span, items.len()));
                }
                // The stack pops the last item of the list first, so its pop
                // order is the list reversed.
                let pop_order = items.iter().rev().cloned().collect::<Vec<_>>();
                let back = stack_from_values(&pop_order);
                Ok(Some(deque_value(Value::list(Vec::new()), back)))
            }
            _ => Err(Error::Runtime(
                "collections.deque requires zero or one list".to_string(),
                span,
            )),
        },
        "collections_push_left" => match args {
            [deque, value] => {
                let (front, back) = deque_parts(span, deque)?;
                let front = stack_cons(span, &front, value.clone())?;
                let updated = deque_value(front, back);
                deque_parts(span, &updated)?;
                Ok(Some(updated))
            }
            _ => Err(Error::Runtime(
                "collections.push_left requires a deque and a value".to_string(),
                span,
            )),
        },
        "collections_push_right" => match args {
            [deque, value] => {
                let (front, back) = deque_parts(span, deque)?;
                let back = stack_cons(span, &back, value.clone())?;
                let updated = deque_value(front, back);
                deque_parts(span, &updated)?;
                Ok(Some(updated))
            }
            _ => Err(Error::Runtime(
                "collections.push_right requires a deque and a value".to_string(),
                span,
            )),
        },
        "collections_pop_left" => match args {
            [deque] => {
                let (front, back) = deque_parts(span, deque)?;
                let (value, front, back) = match stack_uncons(span, &front)? {
                    Some((value, rest)) => (value, rest, back),
                    None => {
                        let (front, back) = deque_rebalance(span, &back, true)?;
                        match stack_uncons(span, &front)? {
                            Some((value, rest)) => (value, rest, back),
                            None => (
                                Value::Nothing(),
                                Value::list(Vec::new()),
                                Value::list(Vec::new()),
                            ),
                        }
                    }
                };
                Ok(Some(deque_pop(value, deque_value(front, back))))
            }
            _ => Err(Error::Runtime(
                "collections.pop_left requires one deque".to_string(),
                span,
            )),
        },
        "collections_pop_right" => match args {
            [deque] => {
                let (front, back) = deque_parts(span, deque)?;
                let (value, front, back) = match stack_uncons(span, &back)? {
                    Some((value, rest)) => (value, front, rest),
                    None => {
                        let (front, back) = deque_rebalance(span, &front, false)?;
                        match stack_uncons(span, &back)? {
                            Some((value, rest)) => (value, front, rest),
                            None => (
                                Value::Nothing(),
                                Value::list(Vec::new()),
                                Value::list(Vec::new()),
                            ),
                        }
                    }
                };
                Ok(Some(deque_pop(value, deque_value(front, back))))
            }
            _ => Err(Error::Runtime(
                "collections.pop_right requires one deque".to_string(),
                span,
            )),
        },
        "collections_namedtuple" => match Value::kinds(args).as_slice() {
            [ValueKind::List(names), ValueKind::List(values)] => {
                if names.len() != values.len() {
                    return Err(Error::Runtime(
                        format!(
                            "collections.namedtuple needs one value per name: {} names and {} values",
                            names.len(),
                            values.len()
                        ),
                        span,
                    ));
                }
                let mut fields = Fields::new();
                for (index, name) in names.iter().enumerate() {
                    let ValueKind::Text(name) = (name).kind() else {
                        return Err(Error::Runtime(
                            "collections.namedtuple field names must be text".to_string(),
                            span,
                        ));
                    };
                    if fields.contains_key(name.as_str()) {
                        return Err(Error::Runtime(
                            format!("collections.namedtuple has duplicate field '{name}'"),
                            span,
                        ));
                    }
                    fields.insert(name.to_string(), values[index].clone());
                }
                Ok(Some(Value::record(fields)))
            }
            _ => Err(Error::Runtime(
                "collections.namedtuple requires a list of names and a list of values".to_string(),
                span,
            )),
        },
        "collections_field" => match Value::kinds(args).as_slice() {
            [ValueKind::Record(fields), ValueKind::Text(name)] => match fields.get(name.as_str()) {
                Some(value) => Ok(Some(value.clone())),
                None => Err(Error::Runtime(
                    format!("Named record has no field '{name}'"),
                    span,
                )),
            },
            _ => Err(Error::Runtime(
                "collections.field requires a named record and a text field name".to_string(),
                span,
            )),
        },
        "input" => read_line(args, span).map(|line| Some(Value::Text(line))),
        "random" => {
            let (min, max) = random_range(span, "random", args, 100.0)?;
            random_int(span, min, max).map(Some)
        }
        "random_seed" => {
            let seed = match Value::kinds(args).as_slice() {
                [ValueKind::Number(seed)] => *seed,
                _ => {
                    return Err(Error::Runtime(
                        "random_seed requires one number, as in random_seed(42)".to_string(),
                        span,
                    ))
                }
            };
            if !seed.is_finite() {
                return Err(Error::Runtime(
                    format!("random_seed requires a finite number, got {seed}"),
                    span,
                ));
            }
            // A double carries 53 bits of integer and is exact up to `2^53`, so
            // truncating loses no low bit of anything a seed can express, and
            // `as u64` on a negative `i64` reinterprets rather than clamps, so
            // `random_seed(-1)` is a different seed from `random_seed(1)`.
            //
            // Past the ends of `i64` the cast saturates rather than wrapping, so
            // `random_seed(1e300)` is the seed `random_seed(9223372036854775807)`
            // names. That is a stated contract and not an accident: a seed
            // outside the machine integer has no bits left to give, and both
            // bounds are reproducible and distinct from each other.
            seed_random(seed.trunc() as i64 as u64);
            Ok(Some(Value::Nothing()))
        }
        // Path module. The functions live in `crate::path` so a path is the
        // host's idea of one rather than a second grammar written here.
        "path_join" | "path_parent" | "path_filename" | "path_stem" | "path_extension"
        | "path_is_absolute" | "path_resolve" | "path_normalize" | "path_list"
        | "path_realpath" | "path_readlink" | "path_same_file" | "path_lstat" => {
            crate::path::builtin(span, name, args).map(Some)
        }
        // Files module. Every one of these takes the text form the corpus uses
        // and the path value `path.*` answers, through the same conversion.
        "files_read" => {
            let path = match args.first().and_then(crate::path::text_of) {
                Some(p) => p,
                _ => {
                    return Err(Error::Runtime(
                        "files.read requires a text path or a path value".to_string(),
                        span,
                    ))
                }
            };
            read_file_through_reactor(path).map(Value::Text).map(Some)
        }
        "files_write" => {
            let (path, content) = match (
                args.first().and_then(crate::path::text_of),
                (args.get(1)).kind(),
            ) {
                (Some(p), Some(ValueKind::Text(c))) => (p, c),
                _ => {
                    return Err(Error::Runtime(
                        "files.write requires two text arguments (a path and text)".to_string(),
                        span,
                    ))
                }
            };
            crate::vfs::write(path, content.as_bytes())
                .map_err(|e| Error::Io(format!("Failed to write '{}': {}", path, e)))?;
            Ok(Some(Value::Nothing()))
        }
        "files_append" => {
            let (path, content) = match (
                args.first().and_then(crate::path::text_of),
                (args.get(1)).kind(),
            ) {
                (Some(p), Some(ValueKind::Text(c))) => (p, c),
                _ => {
                    return Err(Error::Runtime(
                        "files.append requires two text arguments (a path and text)".to_string(),
                        span,
                    ))
                }
            };
            crate::vfs::append(path, &content)
                .map_err(|e| Error::Io(format!("Failed to append to '{}': {}", path, e)))?;
            Ok(Some(Value::Nothing()))
        }
        "files_exists" => {
            let path = match args.first().and_then(crate::path::text_of) {
                Some(p) => p,
                _ => {
                    return Err(Error::Runtime(
                        "files.exists requires a text path or a path value".to_string(),
                        span,
                    ))
                }
            };
            Ok(Some(Value::YesNo(crate::vfs::exists(path))))
        }
        "files_lines" => {
            let path = match args.first().and_then(crate::path::text_of) {
                Some(p) => p,
                _ => {
                    return Err(Error::Runtime(
                        "files.lines requires a text path or a path value".to_string(),
                        span,
                    ))
                }
            };
            let lines = crate::vfs::read_lines(path)
                .map_err(|e| Error::Io(format!("Failed to read '{}': {}", path, e)))?;
            Ok(Some(Value::list(
                lines.into_iter().map(Value::Text).collect(),
            )))
        }
        // The streaming reader: `files.open_lines` answers a handle whose lines
        // are read one at a time, held by `crate::stream`, so a file larger
        // than the host has room for can be walked without reading it whole.
        "files_open_lines" => crate::stream::open(args, span).map(Some),
        "files_next_line" => crate::stream::next_line(args, span).map(Some),
        "files_close" => crate::stream::close(args, span).map(Some),
        "files_delete" => {
            let path = match args.first().and_then(crate::path::text_of) {
                Some(p) => p,
                _ => {
                    return Err(Error::Runtime(
                        "files.delete requires a text path or a path value".to_string(),
                        span,
                    ))
                }
            };
            crate::vfs::remove_file(path)
                .map_err(|e| Error::Io(format!("Failed to delete '{}': {}", path, e)))?;
            Ok(Some(Value::Nothing()))
        }
        "files_copy" => {
            let (from, to) = match (
                args.first().and_then(crate::path::text_of),
                args.get(1).and_then(crate::path::text_of),
            ) {
                (Some(f), Some(t)) => (f, t),
                _ => {
                    return Err(Error::Runtime(
                        "files.copy requires two text arguments (two paths)".to_string(),
                        span,
                    ))
                }
            };
            crate::vfs::copy(from, to)
                .map(|_| Some(Value::Nothing()))
                .map_err(|e| Error::Io(format!("Failed to copy '{}' to '{}': {}", from, to, e)))
        }
        "files_rename" => {
            let (from, to) = match (
                args.first().and_then(crate::path::text_of),
                args.get(1).and_then(crate::path::text_of),
            ) {
                (Some(f), Some(t)) => (f, t),
                _ => {
                    return Err(Error::Runtime(
                        "files.rename requires two text arguments (two paths)".to_string(),
                        span,
                    ))
                }
            };
            crate::vfs::rename(from, to)
                .map(|_| Some(Value::Nothing()))
                .map_err(|e| Error::Io(format!("Failed to rename '{}' to '{}': {}", from, to, e)))
        }
        // Atomically create a file only when nothing is there yet. The second
        // argument is optional content, so a lock file can name its owner in
        // the same step that takes the lock.
        "files_create_exclusive" => {
            let path = match args.first().and_then(crate::path::text_of) {
                Some(path) => path,
                None => {
                    return Err(Error::Runtime(
                        "files.create_exclusive requires a text path or a path value".to_string(),
                        span,
                    ))
                }
            };
            let content = match args.get(1) {
                None => "",
                Some(value) => match value.kind_ref() {
                    Some(ValueKind::Text(text)) => text.as_str(),
                    _ => {
                        return Err(Error::Runtime(
                            "files.create_exclusive content must be text".to_string(),
                            span,
                        ))
                    }
                },
            };
            crate::vfs::create_exclusive(path, content.as_bytes())
                .map(|created| Some(Value::YesNo(created)))
                .map_err(|error| {
                    Error::Io(format!("Failed to create '{path}' exclusively: {error}"))
                })
        }
        // The lock-file spelling of the same atomic create. A program asks
        // `files.try_lock` to learn whether it now owns the lock; releasing it
        // is `files.delete`, and a stale lock is reclaimed by that same call.
        "files_try_lock" => {
            let path = match args.first().and_then(crate::path::text_of) {
                Some(path) => path,
                None => {
                    return Err(Error::Runtime(
                        "files.try_lock requires a text path or a path value".to_string(),
                        span,
                    ))
                }
            };
            crate::vfs::create_exclusive(path, b"")
                .map(|locked| Some(Value::YesNo(locked)))
                .map_err(|error| Error::Io(format!("Failed to lock '{path}': {error}")))
        }
        "sys_exit" => {
            let code = match (args.first()).kind() {
                Some(ValueKind::Number(number))
                    if number.is_finite()
                        && number.fract() == 0.0
                        && number >= i32::MIN as f64
                        && number <= i32::MAX as f64 =>
                {
                    number as i32
                }
                _ => {
                    return Err(Error::Runtime(
                        "sys.exit requires a whole-number status between -2147483648 and \
                         2147483647"
                            .to_string(),
                        span,
                    ))
                }
            };
            request_exit(code);
            Err(Error::Runtime(
                format!("program exited with status {code}"),
                span,
            ))
        }
        // Time module
        "time_now" => {
            let now = since_epoch(current_instant()?, span)?;
            let secs = now.as_secs();
            let nanos = now.subsec_nanos();
            let record = crate::value::Fields::from([
                ("seconds".to_string(), Value::Number(secs as f64)),
                ("nanoseconds".to_string(), Value::Number(nanos as f64)),
            ]);
            Ok(Some(Value::record(record)))
        }
        "time_sleep" => {
            let seconds = match (args.first()).kind() {
                Some(ValueKind::Number(n)) => n,
                _ => {
                    return Err(Error::Runtime(
                        "time.sleep requires a number".to_string(),
                        span,
                    ))
                }
            };
            sleep_for(sleep_duration(seconds, span)?, span)?;
            Ok(Some(Value::Nothing()))
        }
        "time_format" => {
            if args.len() > 3 {
                return Err(Error::Runtime(
                    "time.format requires a date or a number, optional text and optional timezone"
                        .to_string(),
                    span,
                ));
            }
            let format = match (args.get(1)).kind() {
                Some(ValueKind::Text(fmt)) => fmt.to_string(),
                None => "%Y-%m-%d %H:%M:%S".to_string(),
                Some(_) => {
                    return Err(Error::Runtime(
                        "time.format requires a date or a number and optional text".to_string(),
                        span,
                    ))
                }
            };
            let zone = match args.get(2).kind() {
                Some(ValueKind::Text(zone)) => Some(zone.to_string()),
                None => None,
                Some(_) => {
                    return Err(Error::Runtime(
                        "time.format timezone must be text".to_string(),
                        span,
                    ))
                }
            };
            // Validate the zone before reading the instant so an unknown zone
            // is always reported as the invalid zone name, matching every
            // other timezone builtin.
            if let Some(zone) = &zone {
                if !crate::tz::has_zone(zone) {
                    return Err(unknown_zone_error("time.format", zone, span));
                }
            }
            let utc = match (args.first()).kind() {
                Some(ValueKind::Number(timestamp)) => {
                    instant_for_timestamp(timestamp, "time.format", span)?.naive_utc()
                }
                Some(ValueKind::Date(date)) => *date,
                _ => {
                    return Err(Error::Runtime(
                        "time.format requires a date or a number and optional text".to_string(),
                        span,
                    ))
                }
            };
            if let Some(zone) = zone {
                let (local, offset) = localize_in_zone(&zone, utc, "time.format", span)?;
                format_zoned_datetime(local, offset, &format, "time.format", span).map(Some)
            } else {
                formatted_date(utc.and_utc(), &format, "time.format", span).map(Some)
            }
        }
        "time_unix" => {
            let date = match (args.first()).kind() {
                Some(ValueKind::Text(text)) => match parse_iso8601(&text, "time.unix", span) {
                    Ok(date) => date,
                    // The old layout was chrono's `%Y-%m-%d %H:%M:%S`, which
                    // read unpadded fields and a leap second. Falling back to
                    // it keeps those callers' answers without widening the ISO
                    // surface `time.parse` documents.
                    Err(error) => parse_legacy_unix_text(&text).ok_or(error)?,
                },
                Some(ValueKind::Date(date)) => *date,
                _ => {
                    return Err(Error::Runtime(
                        "time.unix requires a text timestamp or a date".to_string(),
                        span,
                    ))
                }
            };
            let seconds = unix_seconds_for(date, "time.unix", span)?;
            // A Unix timestamp is a real number, so the fraction `time.parse`
            // kept belongs in the answer. Dropping it here made the two
            // builtins disagree: the date value held the nanosecond, but the
            // timestamp named the whole second before it. The fraction is
            // positive because `timestamp` floors, which is what makes a
            // pre-epoch fraction such as -0.5 come out with the right sign.
            let nanos = date.nanosecond();
            let fraction = if nanos >= 1_000_000_000 {
                // A leap second is stored as `:59` plus a nanosecond in the
                // next second. The old layout answered the second that begins
                // it, so keep that answer rather than adding a whole second.
                f64::from(nanos - 1_000_000_000) / 1_000_000_000.0
            } else {
                f64::from(nanos) / 1_000_000_000.0
            };
            let whole = seconds as f64;
            let answer = whole + fraction;
            // At 2024's magnitude an `f64` step is about 0.24 microseconds, so
            // adding `.999999999` can round up to the next whole second. That
            // would make the number name 23:59:59 while the date value still
            // names 23:59:58.999999999. Keep the answer strictly inside the
            // second `timestamp()` floored to.
            let answer = if answer >= whole + 1.0 {
                (whole + 1.0).next_down()
            } else {
                answer
            };
            Ok(Some(Value::Number(answer)))
        }
        "time_parse" => {
            let Some(ValueKind::Text(text)) = (args.first()).kind() else {
                return Err(Error::Runtime(
                    "time.parse requires a text timestamp and an optional text layout".to_string(),
                    span,
                ));
            };
            if args.len() > 2 {
                return Err(Error::Runtime(
                    "time.parse requires a text timestamp and an optional text layout".to_string(),
                    span,
                ));
            }
            let date = match (args.get(1)).kind() {
                None => parse_iso8601(&text, "time.parse", span)?,
                Some(ValueKind::Text(format)) => {
                    parse_with_layout(&text, &format, "time.parse", span)?
                }
                Some(_) => {
                    return Err(Error::Runtime(
                        "time.parse requires a text timestamp and an optional text layout"
                            .to_string(),
                        span,
                    ))
                }
            };
            Ok(Some(Value::Date(Box::new(date))))
        }
        "time_from_unix" => {
            let Some(ValueKind::Number(timestamp)) = (args.first()).kind() else {
                return Err(Error::Runtime(
                    "time.from_unix requires a number of seconds".to_string(),
                    span,
                ));
            };
            let instant = instant_for_timestamp(timestamp, "time.from_unix", span)?;
            Ok(Some(Value::Date(Box::new(instant.naive_utc()))))
        }
        "time_monotonic_ns" => {
            if !args.is_empty() {
                return Err(Error::Runtime(
                    "time.monotonic_ns takes no arguments".to_string(),
                    span,
                ));
            }
            Ok(Some(Value::Number(monotonic_nanos() as f64)))
        }
        "time_elapsed_ms" => {
            let now = monotonic_nanos();
            let elapsed = match args.first().kind() {
                None => now,
                Some(ValueKind::Number(start)) => {
                    if args.len() != 1 {
                        return Err(Error::Runtime(
                            "time.elapsed_ms takes no arguments or one monotonic nanosecond reading"
                                .to_string(),
                            span,
                        ));
                    }
                    if !start.is_finite() || start < 0.0 || start > u64::MAX as f64 {
                        return Err(Error::Runtime(
                            format!(
                                "time.elapsed_ms requires a non-negative finite monotonic reading within the u64 nanosecond range, got {start}"
                            ),
                            span,
                        ));
                    }
                    // A reading ahead of this clock cannot happen in one
                    // program, but a host clock or a value computed by hand
                    // could supply one; report zero rather than a negative
                    // elapsed span.
                    let start = start as u64;
                    now.saturating_sub(start)
                }
                Some(_) => {
                    return Err(Error::Runtime(
                        "time.elapsed_ms takes no arguments or one monotonic nanosecond reading"
                            .to_string(),
                        span,
                    ))
                }
            };
            Ok(Some(Value::Number(elapsed as f64 / 1_000_000.0)))
        }
        "time_zones" => {
            if !args.is_empty() {
                return Err(Error::Runtime(
                    "time.zones takes no arguments".to_string(),
                    span,
                ));
            }
            Ok(Some(Value::list(
                crate::tz::zone_names()
                    .into_iter()
                    .map(|name| Value::Text(name.to_string()))
                    .collect(),
            )))
        }
        "time_in_zone" => {
            if args.len() != 2 && args.len() != 3 {
                return Err(Error::Runtime(
                    "time.in_zone requires an instant, a timezone name and an optional format"
                        .to_string(),
                    span,
                ));
            }
            let (zone, utc) = zone_and_instant(&args[..2], "time.in_zone", span, true)?;
            let (local, offset) = localize_in_zone(&zone, utc, "time.in_zone", span)?;
            match args.get(2).kind() {
                None => Ok(Some(Value::Date(Box::new(local)))),
                Some(ValueKind::Text(format)) => {
                    format_zoned_datetime(local, offset, &format, "time.in_zone", span).map(Some)
                }
                Some(_) => Err(Error::Runtime(
                    "time.in_zone format must be text".to_string(),
                    span,
                )),
            }
        }
        "time_to_zone" => {
            if args.len() != 2 {
                return Err(Error::Runtime(
                    "time.to_zone requires a local date or number and a timezone name".to_string(),
                    span,
                ));
            }
            let (zone, local) = zone_and_instant(args, "time.to_zone", span, false)?;
            let utc = crate::tz::utc_time(&zone, local)
                .map_err(|error| Error::Runtime(format!("time.to_zone: {error}"), span))?;
            Ok(Some(Value::Date(Box::new(utc))))
        }
        "time_offset_seconds" => {
            let (zone, instant) = zone_and_instant(args, "time.offset_seconds", span, true)?;
            let offset = crate::tz::offset_seconds(&zone, instant.and_utc().timestamp())
                .ok_or_else(|| unknown_zone_error("time.offset_seconds", &zone, span))?;
            Ok(Some(Value::Number(f64::from(offset))))
        }
        "time_is_dst" => {
            let (zone, instant) = zone_and_instant(args, "time.is_dst", span, true)?;
            let dst = crate::tz::is_dst(&zone, instant.and_utc().timestamp())
                .ok_or_else(|| unknown_zone_error("time.is_dst", &zone, span))?;
            Ok(Some(Value::YesNo(dst)))
        }
        "time_date" => Ok(Some(Value::Date(Box::new(date_from_arguments(
            args,
            "time.date",
            false,
            span,
        )?)))),
        "time_datetime" => Ok(Some(Value::Date(Box::new(date_from_arguments(
            args,
            "time.datetime",
            true,
            span,
        )?)))),
        "time_duration" => Ok(Some(Value::Duration(Box::new(duration_from_arguments(
            args, span,
        )?)))),
        "time_add_years" => {
            let date = expect_date(args.first(), "time.add_years", span)?;
            let amount = whole_argument(args, 1, "time.add_years", "years", span)?;
            Ok(Some(add_calendar(
                span,
                date,
                amount,
                12,
                "time.add_years",
            )?))
        }
        "time_add_months" => {
            let date = expect_date(args.first(), "time.add_months", span)?;
            let amount = whole_argument(args, 1, "time.add_months", "months", span)?;
            Ok(Some(add_calendar(
                span,
                date,
                amount,
                1,
                "time.add_months",
            )?))
        }
        "time_add_days" => {
            let date = expect_date(args.first(), "time.add_days", span)?;
            let amount = whole_argument(args, 1, "time.add_days", "days", span)?;
            Ok(Some(add_fixed(
                span,
                date,
                TimeDelta::try_days(amount),
                "time.add_days",
            )?))
        }
        "time_add_hours" => {
            let date = expect_date(args.first(), "time.add_hours", span)?;
            let amount = whole_argument(args, 1, "time.add_hours", "hours", span)?;
            Ok(Some(add_fixed(
                span,
                date,
                TimeDelta::try_hours(amount),
                "time.add_hours",
            )?))
        }
        "time_add_minutes" => {
            let date = expect_date(args.first(), "time.add_minutes", span)?;
            let amount = whole_argument(args, 1, "time.add_minutes", "minutes", span)?;
            Ok(Some(add_fixed(
                span,
                date,
                TimeDelta::try_minutes(amount),
                "time.add_minutes",
            )?))
        }
        "time_add_seconds" => {
            let date = expect_date(args.first(), "time.add_seconds", span)?;
            let amount = whole_argument(args, 1, "time.add_seconds", "seconds", span)?;
            Ok(Some(add_fixed(
                span,
                date,
                TimeDelta::try_seconds(amount),
                "time.add_seconds",
            )?))
        }
        // Formats module (JSON/CSV)
        "json_parse" => {
            let Some(text) = args.first().and_then(Value::as_text) else {
                return Err(Error::Runtime("json.parse requires text".to_string(), span));
            };
            parse_json(text, span)
                .map(Some)
                .map_err(|e| Error::Runtime(e.to_string(), span))
        }
        "json_stringify" => {
            let value = match args.first() {
                Some(v) => v.clone(),
                _ => {
                    return Err(Error::Runtime(
                        "json.stringify requires a value".to_string(),
                        span,
                    ))
                }
            };
            let text = json_stringify(&value).map_err(|message| Error::Runtime(message, span))?;
            Ok(Some(Value::Text(text)))
        }
        "csv_parse" => {
            let Some(text) = args.first().and_then(Value::as_text) else {
                return Err(Error::Runtime("csv.parse requires text".to_string(), span));
            };
            parse_csv(text, span).map(Some)
        }
        "csv_stringify" => {
            let value = args
                .first()
                .ok_or_else(|| Error::Runtime("csv.stringify requires rows".to_string(), span))?;
            let text = crate::formats::csv_stringify(value)
                .map_err(|message| Error::Runtime(format!("csv.stringify: {message}"), span))?;
            Ok(Some(Value::Text(text)))
        }
        "json_parse_lines" => {
            let Some(text) = args.first().and_then(Value::as_text) else {
                return Err(Error::Runtime(
                    "json.parse_lines requires text".to_string(),
                    span,
                ));
            };
            crate::formats::json_parse_lines(text, |line| {
                parse_json(line, span).map_err(|error| error.message().to_string())
            })
            .map(Some)
            .map_err(|message| Error::Runtime(message, span))
        }
        "json_stringify_lines" => {
            let value = args.first().ok_or_else(|| {
                Error::Runtime("json.stringify_lines requires a list".to_string(), span)
            })?;
            let text = crate::formats::json_stringify_lines(value).map_err(|message| {
                Error::Runtime(format!("json.stringify_lines: {message}"), span)
            })?;
            Ok(Some(Value::Text(text)))
        }
        "json_open_lines" => crate::stream::json_open_lines(args, span).map(Some),
        "json_next_item" => crate::stream::json_next_item(args, span).map(Some),
        "json_close" => crate::stream::json_close(args, span).map(Some),
        "csv_open_stream" => crate::stream::csv_open_stream(args, span).map(Some),
        "csv_next_row" => crate::stream::csv_next_row(args, span).map(Some),
        "csv_close" => crate::stream::csv_close(args, span).map(Some),
        "toml_parse" => {
            let Some(text) = args.first().and_then(Value::as_text) else {
                return Err(Error::Runtime("toml.parse requires text".to_string(), span));
            };
            crate::formats::toml_parse(text)
                .map(Some)
                .map_err(|message| Error::Runtime(message, span))
        }
        "toml_stringify" => {
            let value = args.first().ok_or_else(|| {
                Error::Runtime("toml.stringify requires a record".to_string(), span)
            })?;
            let text = crate::formats::toml_stringify(value)
                .map_err(|message| Error::Runtime(message, span))?;
            Ok(Some(Value::Text(text)))
        }
        "yaml_parse" => {
            let Some(text) = args.first().and_then(Value::as_text) else {
                return Err(Error::Runtime("yaml.parse requires text".to_string(), span));
            };
            crate::formats::yaml_parse(text)
                .map(Some)
                .map_err(|message| Error::Runtime(message, span))
        }
        "yaml_stringify" => {
            let value = args.first().ok_or_else(|| {
                Error::Runtime("yaml.stringify requires a value".to_string(), span)
            })?;
            let text = crate::formats::yaml_stringify(value)
                .map_err(|message| Error::Runtime(message, span))?;
            Ok(Some(Value::Text(text)))
        }
        "xml_parse" => {
            let Some(text) = args.first().and_then(Value::as_text) else {
                return Err(Error::Runtime("xml.parse requires text".to_string(), span));
            };
            crate::formats::xml_parse(text)
                .map(Some)
                .map_err(|message| Error::Runtime(message, span))
        }
        "xml_stringify" => {
            let value = args.first().ok_or_else(|| {
                Error::Runtime("xml.stringify requires an element record".to_string(), span)
            })?;
            let text = crate::formats::xml_stringify(value)
                .map_err(|message| Error::Runtime(message, span))?;
            Ok(Some(Value::Text(text)))
        }
        "zip_write" => {
            let path = args.first().and_then(crate::path::text_of).ok_or_else(|| {
                Error::Runtime("zip.write requires a text path".to_string(), span)
            })?;
            let entries = args.get(1).ok_or_else(|| {
                Error::Runtime("zip.write requires a record of entries".to_string(), span)
            })?;
            let bytes = crate::formats::zip_write(entries)
                .map_err(|message| Error::Runtime(format!("zip.write: {message}"), span))?;
            crate::vfs::write_bytes(path, &bytes)
                .map_err(|error| Error::Io(format!("Failed to write '{path}': {error}")))?;
            Ok(Some(Value::Nothing()))
        }
        "zip_read" => {
            let path = args
                .first()
                .and_then(crate::path::text_of)
                .ok_or_else(|| Error::Runtime("zip.read requires a text path".to_string(), span))?;
            let bytes = crate::vfs::read_bytes(path).map_err(|error| {
                Error::Io(format!("zip.read: Failed to read '{path}': {error}"))
            })?;
            crate::formats::zip_read(&bytes)
                .map(Some)
                .map_err(|message| Error::Runtime(format!("zip.read: {message}"), span))
        }
        "tar_write" => {
            let path = args.first().and_then(crate::path::text_of).ok_or_else(|| {
                Error::Runtime("tar.write requires a text path".to_string(), span)
            })?;
            let entries = args.get(1).ok_or_else(|| {
                Error::Runtime("tar.write requires a record of entries".to_string(), span)
            })?;
            let bytes = crate::formats::tar_write(entries)
                .map_err(|message| Error::Runtime(format!("tar.write: {message}"), span))?;
            crate::vfs::write_bytes(path, &bytes)
                .map_err(|error| Error::Io(format!("Failed to write '{path}': {error}")))?;
            Ok(Some(Value::Nothing()))
        }
        "tar_read" => {
            let path = args
                .first()
                .and_then(crate::path::text_of)
                .ok_or_else(|| Error::Runtime("tar.read requires a text path".to_string(), span))?;
            let bytes = crate::vfs::read_bytes(path).map_err(|error| {
                Error::Io(format!("tar.read: Failed to read '{path}': {error}"))
            })?;
            crate::formats::tar_read(&bytes)
                .map(Some)
                .map_err(|message| Error::Runtime(format!("tar.read: {message}"), span))
        }
        // The opt-in native bridge. Every arm is capability-gated inside
        // `ffi`, because `ffi` is denied by default: `guard` above only runs
        // when a sandbox is installed, and `ffi` must be refused even when one
        // is not.
        "ffi_open" => {
            crate::capability::check_ffi("ffi.open", span)?;
            let path = args.first().ok_or_else(|| {
                Error::Runtime(
                    "ffi.open requires a path to a shared library".to_string(),
                    span,
                )
            })?;
            crate::ffi::open(path, span).map(Some)
        }
        "ffi_symbol" => {
            crate::capability::check_ffi("ffi.symbol", span)?;
            let library = args.first().ok_or_else(|| {
                Error::Runtime(
                    "ffi.symbol requires a library handle and a symbol name".to_string(),
                    span,
                )
            })?;
            let name = args.get(1).ok_or_else(|| {
                Error::Runtime("ffi.symbol requires a symbol name".to_string(), span)
            })?;
            crate::ffi::symbol(library, name, span).map(Some)
        }
        "ffi_call" => {
            crate::capability::check_ffi("ffi.call", span)?;
            let symbol = args.first().ok_or_else(|| {
                Error::Runtime(
                    "ffi.call requires a symbol handle, a signature and a list of arguments"
                        .to_string(),
                    span,
                )
            })?;
            let signature = args
                .get(1)
                .ok_or_else(|| Error::Runtime("ffi.call requires a signature".to_string(), span))?;
            let arguments = args.get(2).ok_or_else(|| {
                Error::Runtime("ffi.call requires a list of arguments".to_string(), span)
            })?;
            crate::ffi::call(symbol, signature, arguments, span).map(Some)
        }
        "ffi_close" => {
            crate::capability::check_ffi("ffi.close", span)?;
            let handle = args
                .first()
                .ok_or_else(|| Error::Runtime("ffi.close requires a handle".to_string(), span))?;
            crate::ffi::close(handle, span).map(Some)
        }
        // Network module
        "network_get" => {
            let url = match (args.first()).kind() {
                Some(ValueKind::Text(u)) => u,
                _ => {
                    return Err(Error::Runtime(
                        "network.get requires a URL".to_string(),
                        span,
                    ))
                }
            };
            network_get(&url, span).map(Some)
        }
        "network_post" => {
            let (url, data) = match ((args.first()).kind(), (args.get(1)).kind()) {
                (Some(ValueKind::Text(u)), Some(ValueKind::Text(d))) => (u, d),
                _ => {
                    return Err(Error::Runtime(
                        "network.post requires URL and data".to_string(),
                        span,
                    ))
                }
            };
            network_post(&url, &data, span).map(Some)
        }
        // Testing module
        "expect" | "assert" => {
            let (actual, expected) = match (args.first(), args.get(1)) {
                (Some(a), Some(e)) => (a.clone(), e.clone()),
                _ => {
                    return Err(Error::Runtime(
                        "expect requires two arguments".to_string(),
                        span,
                    ))
                }
            };
            // The same library call the `expect` statement and the bytecode VM
            // use, so a failing assertion reads identically however it was
            // reached.
            crate::testing::assertions::assert_values_equal(&expected, &actual)
                .map_err(|failure| Error::Runtime(failure.to_string(), span))?;
            Ok(Some(Value::Nothing()))
        }
        // Console module
        "console_log" => {
            if let Some(arg) = args.first() {
                // The same boundary `say` uses, for the same reason: a page that
                // can collect `say` but not `console.log` collected half a
                // program's output.
                crate::wasm::emit(&format!("{}\n", arg));
            }
            Ok(Some(Value::Nothing()))
        }
        "console_error" => {
            if let Some(arg) = args.first() {
                // Deliberately *not* the capture. stderr is where a program's
                // diagnostics go and stdout is where its output goes; folding
                // the two together would change what the native binary writes on
                // each stream, which is the thing the playground promises not to
                // do. The page has its own surface for it.
                eprintln!("{}", arg);
            }
            Ok(Some(Value::Nothing()))
        }
        "console_clear" => {
            crate::wasm::emit("\x1B[2J\x1B[1H");
            Ok(Some(Value::Nothing()))
        }
        // Logging module
        "logging_debug" | "logging_info" | "logging_warn" | "logging_error" => {
            let level = match name {
                "logging_debug" => crate::logging::Level::Debug,
                "logging_info" => crate::logging::Level::Info,
                "logging_warn" => crate::logging::Level::Warn,
                _ => crate::logging::Level::Error,
            };
            let message = match Value::kinds(args).as_slice() {
                [ValueKind::Text(message)] => message.clone(),
                _ => {
                    return Err(Error::Runtime(
                        format!(
                            "logging.{} requires one text message",
                            name.trim_start_matches("logging_")
                        ),
                        span,
                    ))
                }
            };
            crate::logging::write(level, &message).map_err(|e| {
                Error::Io(format!(
                    "logging.{} could not write to its destination: {e} (at {span})",
                    name.trim_start_matches("logging_")
                ))
            })?;
            Ok(Some(Value::Nothing()))
        }
        "logging_set_level" => {
            let kinds = Value::kinds(args);
            let level = match kinds.as_slice() {
                [ValueKind::Text(level)] => level,
                _ => {
                    return Err(Error::Runtime(
                        "logging.set_level requires one text level".to_string(),
                        span,
                    ))
                }
            };
            crate::logging::set_level(level).map_err(|message| Error::Runtime(message, span))?;
            Ok(Some(Value::Nothing()))
        }
        "logging_level" => {
            if !args.is_empty() {
                return Err(Error::Runtime(
                    "logging.level takes no arguments".to_string(),
                    span,
                ));
            }
            Ok(Some(Value::Text(crate::logging::level())))
        }
        "logging_set_timestamps" => {
            let on = match Value::kinds(args).as_slice() {
                [ValueKind::YesNo(on)] => *on,
                _ => {
                    return Err(Error::Runtime(
                        "logging.set_timestamps requires one yes/no value".to_string(),
                        span,
                    ))
                }
            };
            crate::logging::set_timestamps(on);
            Ok(Some(Value::Nothing()))
        }
        "logging_set_destination" => {
            let kinds = Value::kinds(args);
            let destination = match kinds.as_slice() {
                [ValueKind::Text(destination)] => destination,
                _ => {
                    return Err(Error::Runtime(
                        "logging.set_destination requires one text destination".to_string(),
                        span,
                    ))
                }
            };
            crate::logging::set_destination(destination)
                .map_err(|message| Error::Runtime(message, span))?;
            Ok(Some(Value::Nothing()))
        }
        "logging_reset" => {
            if !args.is_empty() {
                return Err(Error::Runtime(
                    "logging.reset takes no arguments".to_string(),
                    span,
                ));
            }
            crate::logging::reset();
            Ok(Some(Value::Nothing()))
        }
        // Random module
        "random_number" => {
            let (min, max) = random_range(span, "random_number", args, 1.0)?;
            random_float(span, min, max).map(Some)
        }
        "random_choice" => {
            if let Some(items) = args.first().and_then(Value::as_list) {
                if items.is_empty() {
                    // An empty list has no member to choose, so there is no
                    // answer to give. `nothing` used to be handed back, which is
                    // a value the program could not tell apart from a choice
                    // that had not happened yet.
                    return Err(Error::Runtime(
                        "random_choice requires a list with at least one element".to_string(),
                        span,
                    ));
                }
                let idx = (next_bits() % items.len() as u64) as usize;
                Ok(Some(items[idx].clone()))
            } else {
                Err(Error::Runtime(
                    "random_choice requires a list".to_string(),
                    span,
                ))
            }
        }
        "random_shuffle" => {
            if let Some(items) = args.first().and_then(Value::as_list) {
                let mut shuffled = items.to_vec();
                // Fisher-Yates, drawing a fresh index at each step. It used to
                // compute one `seed` and use `seed % (i + 1)` for every swap,
                // which is not a shuffle at all: the permutation was a fixed
                // function of one clock reading, the same for every input of the
                // same length.
                for i in (1..shuffled.len()).rev() {
                    let j = (next_bits() % (i as u64 + 1)) as usize;
                    shuffled.swap(i, j);
                }
                Ok(Some(Value::list(shuffled)))
            } else {
                Err(Error::Runtime(
                    "random_shuffle requires a list".to_string(),
                    span,
                ))
            }
        }
        // Type conversion
        "type_of" => {
            let type_name = args.first().map(|v| v.type_name()).unwrap_or("nothing");
            Ok(Some(Value::Text(type_name.to_string())))
        }
        "weak" => {
            if args.len() != 1 {
                return Err(Error::Runtime(
                    "weak takes exactly one argument".to_string(),
                    span,
                ));
            }
            let Some(weak) = args[0].downgrade() else {
                return Err(Error::Runtime(
                    format!(
                        "weak requires a list, record, object, function, text, date, duration, \
                         decimal or bigint, got {}",
                        args[0].type_name()
                    ),
                    span,
                ));
            };
            Ok(Some(Value::Weak(weak)))
        }
        "upgrade" => {
            if args.len() != 1 {
                return Err(Error::Runtime(
                    "upgrade takes exactly one weak reference".to_string(),
                    span,
                ));
            }
            let mut is_weak = false;
            let upgraded = args[0].with_kind(|kind| {
                if let ValueKind::Weak(weak) = kind {
                    is_weak = true;
                    weak.upgrade()
                } else {
                    None
                }
            });
            if !is_weak {
                return Err(Error::Runtime(
                    format!(
                        "upgrade requires a weak reference, got {}",
                        args[0].type_name()
                    ),
                    span,
                ));
            }
            Ok(Some(upgraded.unwrap_or_else(Value::Nothing)))
        }
        "is_alive" => {
            if args.len() != 1 {
                return Err(Error::Runtime(
                    "is_alive takes exactly one weak reference".to_string(),
                    span,
                ));
            }
            let mut is_weak = false;
            let alive = args[0].with_kind(|kind| {
                if let ValueKind::Weak(weak) = kind {
                    is_weak = true;
                    weak.is_alive()
                } else {
                    false
                }
            });
            if !is_weak {
                return Err(Error::Runtime(
                    format!(
                        "is_alive requires a weak reference, got {}",
                        args[0].type_name()
                    ),
                    span,
                ));
            }
            Ok(Some(Value::YesNo(alive)))
        }
        // The conversion and list builtins `stdlib::builtins` registers and
        // this function did not answer. A program could name every one of them
        // and each call failed with `Unknown function`, which is the message for
        // a name nothing implements — not for a name the language documents.
        "to_number" => {
            let Some(text) = args.first().and_then(Value::as_text) else {
                return Err(Error::Runtime(
                    "to_number requires a text argument".to_string(),
                    span,
                ));
            };
            // The same parse the lexer does, so a number written in a program
            // and the same number written as text are one value bit for bit.
            let number: f64 = text
                .trim()
                .parse()
                .map_err(|_| Error::Runtime(format!("Cannot read '{text}' as a number"), span))?;
            crate::value::finite_number(number, span)
                .map(Value::Number)
                .map(Some)
        }
        "to_text" => {
            let text = match args.first() {
                Some(value) => value.to_string(),
                None => {
                    return Err(Error::Runtime(
                        "to_text requires an argument".to_string(),
                        span,
                    ))
                }
            };
            Ok(Some(Value::Text(text)))
        }
        "push" => {
            let (items, value) = match (args.first().and_then(Value::as_list), args.get(1)) {
                (Some(items), Some(value)) => (items, value),
                _ => {
                    return Err(Error::Runtime(
                        "push requires a list and a value".to_string(),
                        span,
                    ))
                }
            };
            let mut pushed = items.clone();
            pushed.push(value.clone());
            Ok(Some(Value::List(pushed)))
        }
        // `bytes.from_text` and `bytes.write` are the whole of a binary file
        // API, and there was none: `files.write` writes the UTF-8 of a text, so
        // a program had no way to write a byte it could not spell. That is not
        // a gap a self-hosted compiler can be written around — its output is
        // bytes — so it is the minimum binary output a language with a
        // bytecode format needs.
        "bytes_from_text" => {
            let text = match (args.first()).kind() {
                Some(ValueKind::Text(text)) => text,
                _ => {
                    return Err(Error::Runtime(
                        "bytes.from_text requires a text argument".to_string(),
                        span,
                    ))
                }
            };
            Ok(Some(Value::list(
                text.as_bytes()
                    .iter()
                    .map(|byte| Value::Number(*byte as f64))
                    .collect(),
            )))
        }
        "bytes_write" => {
            let (path, bytes) = match (
                args.first().and_then(crate::path::text_of),
                (args.get(1)).kind(),
            ) {
                (Some(path), Some(ValueKind::List(bytes))) => (path, bytes),
                _ => {
                    return Err(Error::Runtime(
                        "bytes.write requires a path and a list of byte values".to_string(),
                        span,
                    ))
                }
            };
            let mut out = Vec::with_capacity(bytes.len());
            for byte in bytes.iter() {
                let ValueKind::Number(value) = (byte).kind() else {
                    return Err(Error::Runtime(
                        format!(
                            "bytes.write was given a {} where a byte belongs",
                            byte.type_name()
                        ),
                        span,
                    ));
                };
                // A byte is 0..=255, and the check is on the value rather than
                // on a cast, so `bytes.write("f", [256])` is a refusal with a
                // message instead of a file holding a wrapped zero.
                if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > 255.0 {
                    return Err(Error::Runtime(
                        format!("bytes.write was given {value}, which is not a byte (0 to 255)"),
                        span,
                    ));
                }
                out.push(value as u8);
            }
            // Through the filesystem shim, like `files.write`: `std::fs` here
            // would compile for `wasm32-unknown-unknown`, pass every native test
            // and fail at runtime there, leaving the two write paths pointing at
            // two different filesystems in the one build that has both.
            crate::vfs::write_bytes(path, &out)
                .map_err(|e| Error::Io(format!("Failed to write '{}': {}", path, e)))?;
            Ok(Some(Value::Nothing()))
        }
        "bytes_text" => {
            // The inverse of `bytes.from_text`, so a program that reads a byte
            // list does not have to give up and start again with text: the
            // self-hosted compiler lexes bytes and still needs to say what a
            // name is.
            let bytes = match (args.first()).kind() {
                Some(ValueKind::List(bytes)) => bytes,
                _ => {
                    return Err(Error::Runtime(
                        "bytes.text requires a list of byte values".to_string(),
                        span,
                    ))
                }
            };
            let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
            for byte in bytes.iter() {
                let ValueKind::Number(value) = (byte).kind() else {
                    return Err(Error::Runtime(
                        format!(
                            "bytes.text was given a {} where a byte belongs",
                            byte.type_name()
                        ),
                        span,
                    ));
                };
                if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > 255.0 {
                    return Err(Error::Runtime(
                        format!("bytes.text was given {value}, which is not a byte (0 to 255)"),
                        span,
                    ));
                }
                out.push(value as u8);
            }
            // Not every byte list is text, and the failure names the byte
            // rather than reporting a replacement character three files later.
            match String::from_utf8(out) {
                Ok(text) => Ok(Some(Value::Text(text))),
                Err(e) => Err(Error::Runtime(
                    format!("bytes.text was given bytes that are not text: {e}"),
                    span,
                )),
            }
        }
        // Struct packing: the fixed-width, endian-explicit reads and writes a
        // bytecode header or a network packet is made of. `bytes` could write a
        // byte it could not spell and had no way to say what four of them
        // *mean*, so a program reading a length prefix had to shift and add its
        // own way to the wrong answer. The order is in the name rather than a
        // default, because a default is the bug: `u32` alone is ambiguous and
        // half the formats in the world pick each.
        "bytes_create" => Ok(Some(bytes_create(span, args)?)),
        "bytes_read_u8" => Ok(Some(bytes_read(span, "bytes.read_u8", 1, true, args)?)),
        "bytes_read_u16_le" => Ok(Some(bytes_read(span, "bytes.read_u16_le", 2, true, args)?)),
        "bytes_read_u16_be" => Ok(Some(bytes_read(span, "bytes.read_u16_be", 2, false, args)?)),
        "bytes_read_u32_le" => Ok(Some(bytes_read(span, "bytes.read_u32_le", 4, true, args)?)),
        "bytes_read_u32_be" => Ok(Some(bytes_read(span, "bytes.read_u32_be", 4, false, args)?)),
        "bytes_read_u64_le" => Ok(Some(bytes_read(span, "bytes.read_u64_le", 8, true, args)?)),
        "bytes_read_u64_be" => Ok(Some(bytes_read(span, "bytes.read_u64_be", 8, false, args)?)),
        "bytes_write_u8" => Ok(Some(bytes_write(span, "bytes.write_u8", 1, true, args)?)),
        "bytes_write_u16_le" => Ok(Some(bytes_write(
            span,
            "bytes.write_u16_le",
            2,
            true,
            args,
        )?)),
        "bytes_write_u16_be" => Ok(Some(bytes_write(
            span,
            "bytes.write_u16_be",
            2,
            false,
            args,
        )?)),
        "bytes_write_u32_le" => Ok(Some(bytes_write(
            span,
            "bytes.write_u32_le",
            4,
            true,
            args,
        )?)),
        "bytes_write_u32_be" => Ok(Some(bytes_write(
            span,
            "bytes.write_u32_be",
            4,
            false,
            args,
        )?)),
        "bytes_write_u64_le" => Ok(Some(bytes_write(
            span,
            "bytes.write_u64_le",
            8,
            true,
            args,
        )?)),
        "bytes_write_u64_be" => Ok(Some(bytes_write(
            span,
            "bytes.write_u64_be",
            8,
            false,
            args,
        )?)),
        "hex_encode" => {
            let bytes = bytes_argument(span, "hex.encode", args.first())?;
            Ok(Some(Value::Text(hex::encode(bytes))))
        }
        "hex_decode" => {
            let text = match (args.first()).kind() {
                Some(ValueKind::Text(text)) => text,
                _ => {
                    return Err(Error::Runtime(
                        "hex.decode requires a text argument".to_string(),
                        span,
                    ))
                }
            };
            Ok(Some(Value::list(
                decode_hex(span, &text)?
                    .into_iter()
                    .map(|byte| Value::Number(byte as f64))
                    .collect(),
            )))
        }
        "base64_encode" => {
            let bytes = bytes_argument(span, "base64.encode", args.first())?;
            Ok(Some(Value::Text(STANDARD.encode(bytes))))
        }
        "base64_decode" => {
            let text = match (args.first()).kind() {
                Some(ValueKind::Text(text)) => text,
                _ => {
                    return Err(Error::Runtime(
                        "base64.decode requires a text argument".to_string(),
                        span,
                    ))
                }
            };
            Ok(Some(Value::list(
                decode_base64(span, &text)?
                    .into_iter()
                    .map(|byte| Value::Number(byte as f64))
                    .collect(),
            )))
        }
        "hash_sha256" => {
            let bytes = bytes_argument(span, "hash.sha256", args.first())?;
            Ok(Some(Value::Text(hex::encode(Sha256::digest(bytes)))))
        }
        "hash_sha512" => {
            let bytes = bytes_argument(span, "hash.sha512", args.first())?;
            Ok(Some(Value::Text(hex::encode(Sha512::digest(bytes)))))
        }
        "uuid_generate" => {
            let mut bytes = [0u8; 16];
            crate::random::fill(&mut bytes).map_err(|error| {
                Error::Runtime(
                    format!("uuid.generate: could not read random bytes: {error}"),
                    span,
                )
            })?;
            Ok(Some(Value::Text(
                uuid::Builder::from_random_bytes(bytes)
                    .into_uuid()
                    .to_string(),
            )))
        }
        "uuid_parse" => {
            let text = match (args.first()).kind() {
                Some(ValueKind::Text(text)) => text,
                _ => {
                    return Err(Error::Runtime(
                        "uuid.parse requires a text argument".to_string(),
                        span,
                    ))
                }
            };
            match uuid::Uuid::parse_str(&text) {
                Ok(id) => Ok(Some(Value::Text(id.hyphenated().to_string()))),
                Err(_) => Err(Error::Runtime(
                    format!("uuid.parse: '{text}' is not a UUID"),
                    span,
                )),
            }
        }
        "sys_argv" => Ok(Some(Value::list(
            program_args()
                .iter()
                .map(|argument| Value::Text(argument.clone()))
                .collect(),
        ))),
        "sys_parse" => {
            let Some(declaration) = args.first() else {
                return Err(Error::Runtime(
                    "sys.parse requires a list of flag declarations".to_string(),
                    span,
                ));
            };
            let arguments = match (args.get(1)).kind() {
                None => program_args(),
                Some(ValueKind::List(items)) => {
                    let mut arguments = Vec::with_capacity(items.len());
                    for (index, item) in items.iter().enumerate() {
                        match (item).kind() {
                            ValueKind::Text(text) => arguments.push(text.to_string()),
                            other => {
                                return Err(Error::Runtime(
                                    format!(
                                    "sys.parse expects a list of text arguments, but item {} is {}",
                                    index + 1,
                                    other.type_name()
                                ),
                                    span,
                                ))
                            }
                        }
                    }
                    arguments
                }
                Some(other) => {
                    return Err(Error::Runtime(
                        format!(
                            "sys.parse expects its arguments as a list of text, but was given {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
            };
            Ok(Some(crate::cli::parse(declaration, &arguments, span)?))
        }
        _ => Ok(None),
    }
}

/// The arguments after the program path, for `sys.argv()`.
///
/// The CLI sets them when it runs a file and nothing else does, so a program run
/// from the REPL or from a test sees an empty list rather than the arguments of
/// whatever process happens to be running.
fn program_args() -> Vec<String> {
    PROGRAM_ARGS
        .lock()
        .map(|args| args.clone())
        .unwrap_or_default()
}

/// Where `sys.argv()` reads from. See [`set_program_args`].
static PROGRAM_ARGS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Records the arguments that follow the program path, for `sys.argv()`.
///
/// A program has no other way to be told what it was asked to do: `rb run` takes
/// a path and nothing else, so a compiler written in Redblue could not be given
/// a file to compile.
pub fn set_program_args(args: Vec<String>) {
    if let Ok(mut slot) = PROGRAM_ARGS.lock() {
        *slot = args;
    }
}

/// The arguments [`set_program_args`] recorded, for a caller that has to put
/// back what it found.
///
/// Setting them is one-way: a caller that publishes arguments of its own over
/// someone else's — the bootstrap ladder's stage 2, which runs a compiler with
/// an input and an output path — would otherwise leave its paths in place for
/// whatever reads `sys.argv()` next in the same process. Reading them here is
/// what lets it save, set, and restore.
pub fn take_program_args() -> Vec<String> {
    std::mem::take(
        &mut *PROGRAM_ARGS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

/// The status a running program asked to exit with, or `NO_EXIT` when it has
/// not.
///
/// `sys.exit` cannot unwind the Rust call stack the way a `return` can: it is a
/// language-level request to stop the whole process. The builtin records the
/// code here and fails the current call, and the CLI turns that recorded code
/// into the process status. A library caller sees the failure as an ordinary
/// `Runtime` error and can [`take_requested_exit`] to tell "the program asked to
/// stop" from "the program broke".
///
/// The sentinel is `i64::MIN`, not `-1`: every `i32` is a valid status here, and
/// `sys.exit(-1)` has to stay distinguishable from "no exit was requested".
const NO_EXIT: i64 = i64::MIN;
static REQUESTED_EXIT: AtomicI64 = AtomicI64::new(NO_EXIT);

/// Records that the running program asked to exit with `code`.
pub fn request_exit(code: i32) {
    REQUESTED_EXIT.store(code as i64, Ordering::SeqCst);
}

/// Reads and clears the recorded exit status, if a program asked for one.
pub fn take_requested_exit() -> Option<i32> {
    let code = REQUESTED_EXIT.swap(NO_EXIT, Ordering::SeqCst);
    (code != NO_EXIT).then_some(code as i32)
}

/// Runs one blocking I/O task on a bounded persistent dedicated worker while
/// the calling thread parks on the shared reactor event loop.
///
/// Calls reuse a fixed pool of dedicated workers capped at
/// [`crate::scheduler::MAX_DEDICATED_IO_WORKERS`] threads split into reserved
/// timed and no-timeout pools; additional calls queue for a slot instead of
/// spawning an unbounded number of OS threads. Timed calls (`network.get` /
/// `network.post`) can never be starved by blocked no-timeout calls
/// (`files.read` on a FIFO or device file), and vice versa. The worker signals
/// a manual reactor handle and [`crate::reactor::Reactor::park`] waits for it;
/// `timeout` bounds both the queue wait and the reactor wait, while `None`
/// preserves the blocking completion contract of `files.read` after a slot is
/// acquired (its queue wait is still bounded by
/// [`crate::scheduler::UNTIMED_IO_QUEUE_WAIT`]). If the reactor or its manual
/// handle cannot be created the caller waits on the worker's result condition
/// variable under the same timeout instead, and a worker dispatch failure runs
/// the closure directly on this thread while retaining the slot permit, keeping
/// the call total without exceeding the worker cap. Nested calls made from a
/// dedicated worker execute inline so they cannot self-deadlock. WebAssembly
/// has no threads and stays on the direct path.
#[cfg(not(target_arch = "wasm32"))]
fn run_blocking_io<T, F>(
    task: F,
    timeout: Option<std::time::Duration>,
) -> std::result::Result<T, crate::scheduler::TaskError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    crate::scheduler::run_dedicated_io(task, timeout)
}

/// Maps a blocking-I/O worker failure for `files.read` to the user-visible
/// error that names both the call and the path instead of exposing a bare
/// `TaskError` from the dedicated worker pool.
#[cfg(not(target_arch = "wasm32"))]
fn read_file_worker_error(path: &str, error: crate::scheduler::TaskError) -> Error {
    use crate::scheduler::TaskError;

    match error {
        TaskError::PoolBusy => Error::Io(format!(
            "Failed to read '{}': files.read could not start: all blocking I/O worker slots are busy",
            path
        )),
        TaskError::Timeout => Error::Io(format!(
            "Failed to read '{}': files.read timed out waiting for the blocking I/O worker: {error}",
            path
        )),
        TaskError::Cancelled => Error::Io(format!(
            "Failed to read '{}': files.read blocking I/O worker was cancelled",
            path
        )),
        TaskError::Panicked(message) => Error::Io(format!(
            "Failed to read '{}': files.read blocking I/O worker panicked: {message}",
            path
        )),
    }
}

/// Runs `path` through the supplied blocking-I/O seam and maps both the inner
/// filesystem result and any dedicated-worker `TaskError` to the user-visible
/// `Error` shape returned by `files.read`.
#[cfg(not(target_arch = "wasm32"))]
fn read_file_through_reactor_with<F>(path: &str, run: F) -> crate::error::Result<String>
where
    F: FnOnce() -> std::result::Result<std::io::Result<String>, crate::scheduler::TaskError>,
{
    match run() {
        Ok(result) => {
            result.map_err(|error| Error::Io(format!("Failed to read '{}': {}", path, error)))
        }
        Err(error) => Err(read_file_worker_error(path, error)),
    }
}

/// Reads `path` as text through the reactor-backed blocking I/O path.
fn read_file_through_reactor(path: &str) -> crate::error::Result<String> {
    #[cfg(target_arch = "wasm32")]
    {
        crate::vfs::read_to_string(path)
            .map_err(|error| Error::Io(format!("Failed to read '{}': {}", path, error)))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let owned = path.to_string();
        read_file_through_reactor_with(path, move || {
            run_blocking_io(move || crate::vfs::read_to_string(&owned), None)
        })
    }
}

/// The whole-request timeout for `network.get` and `network.post`: connect,
/// send, headers and body read together. It is here because
/// `reqwest::blocking::Client::new()` has no timeout of its own, and a client
/// without one waits for the operating system's own connect timeout — about
/// two and a half minutes on Linux, and forever on a connection that is
/// accepted and never answered.
pub const NETWORK_TIMEOUT_SECS: u64 = 10;

/// Extra time allowed for the dedicated blocking-I/O worker to report a
/// completed request back through the reactor after the HTTP client's own
/// `NETWORK_TIMEOUT_SECS` bound has elapsed. This keeps the reactor wait bounded
/// too, so a lost completion signal becomes a clean `Error::Runtime` instead of
/// an indefinite park.
const NETWORK_COMPLETION_GRACE_SECS: u64 = 5;

/// The connect timeout for the same two functions, so a host that drops
/// packets is given up on before the whole-request timeout is reached.
pub const NETWORK_CONNECT_TIMEOUT_SECS: u64 = 5;

/// The largest response body `network.get` and `network.post` will hold.
///
/// A timeout bounds how long a request may take; it does not bound how much it
/// returns. `Response::text` reads to the end of the body and only then hands it
/// back, so a host that streams a gigabyte makes the interpreter allocate a
/// gigabyte before the program can look at a single byte of it — and the size
/// is chosen by the other end, not by the program. Eight mebibytes is the same
/// order as the largest file the archive readers accept, and it is far past
/// anything an English-like `network.get` call is asked to fetch.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub const NETWORK_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Reads a response body, holding at most `limit + 1` bytes of it.
///
/// A body is untrusted: its length is decided by the other end, and a
/// `Content-Length` header is a claim rather than a bound, so it cannot be used
/// to refuse a body before reading one. [`std::io::Read::take`] can: it stops
/// the reader at `limit + 1` bytes, and the one byte past the limit is how the
/// caller learns the body did not fit without ever holding the rest of it.
///
/// This is a plain `std::io` function rather than something inside the two
/// `network` builtins so the boundary can be tested without a network: the
/// limit is the interesting part, and a test that needs a server to reach it is
/// a test that runs only sometimes.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub fn read_body_bounded<R: std::io::Read>(reader: R, limit: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;

    let mut body = Vec::new();
    reader
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut body)?;
    Ok(body)
}

/// The `;`-separated parameters of a `Content-Type` header value.
///
/// A parameter value may be quoted, and a quoted value may contain the
/// separator itself: `foo="a;charset=utf-16"` is one parameter whose value is
/// `a;charset=utf-16`, not a `foo` parameter followed by a `charset` one. A
/// plain `split(';')` reads the second way, and the charset it finds there is
/// the one the *other* parameter happens to spell — an attacker-chosen header
/// can use that to make the body decode with the wrong encoding. So the scan
/// tracks double quotes (and a backslash escape inside them) and splits only on
/// a `;` that is not inside one.
#[cfg(not(target_arch = "wasm32"))]
fn content_type_parameters(content_type: &str) -> Vec<&str> {
    let mut parameters = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;

    for (index, character) in content_type.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_quotes = false;
            }
            continue;
        }
        match character {
            '"' => in_quotes = true,
            ';' => {
                parameters.push(&content_type[start..index]);
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }

    parameters.push(&content_type[start..]);
    parameters
}

/// Extracts the `charset` parameter from a `Content-Type` header value.
#[cfg(not(target_arch = "wasm32"))]
fn charset_from_content_type(content_type: &str) -> Option<String> {
    for parameter in content_type_parameters(content_type).into_iter().skip(1) {
        let (name, value) = match parameter.split_once('=') {
            Some(pair) => pair,
            None => continue,
        };
        if name.trim().eq_ignore_ascii_case("charset") {
            let label = value.trim().trim_matches('"');
            if !label.is_empty() {
                return Some(label.to_string());
            }
        }
    }
    None
}

/// The charset a response declared in its `Content-Type` header, if any.
#[cfg(not(target_arch = "wasm32"))]
fn response_charset(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(charset_from_content_type)
}

/// Decodes an already-bounded body the way `Response::text` did: through the
/// charset the server declared, defaulting to UTF-8 when there is none or the
/// label is unknown. Invalid bytes become replacement characters rather than an
/// error.
#[cfg(not(target_arch = "wasm32"))]
fn decode_body(body: &[u8], charset: Option<&str>) -> String {
    let encoding = charset
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = encoding.decode(body);
    text.into_owned()
}

/// The body of `reader` as text, refused when it does not fit the cap.
///
/// The cap is checked after the read rather than before it because a
/// `Content-Length` header is the other end's claim: a body that omits it or
/// lies about it would otherwise stream past any check made on the headers
/// alone. [`read_body_bounded`] is what makes the read itself bounded, so the
/// length test here is only the verdict on a body that has already been held
/// to `NETWORK_MAX_BODY_BYTES + 1` bytes. Taking the reader rather than a
/// `Response` keeps both the refusal and the charset decode testable with a
/// `Cursor` and no network.
#[cfg(not(target_arch = "wasm32"))]
fn bounded_text<R: std::io::Read>(
    reader: R,
    charset: Option<&str>,
    call: &str,
    span: Span,
) -> Result<String> {
    let body = read_body_bounded(reader, NETWORK_MAX_BODY_BYTES)
        .map_err(|e| Error::Runtime(format!("Failed to read response: {}", e), span))?;
    if body.len() > NETWORK_MAX_BODY_BYTES {
        return Err(Error::Runtime(
            format!(
                "network.{call} response body is larger than the \
                 {NETWORK_MAX_BODY_BYTES}-byte limit, so it was refused rather than \
                 read into memory"
            ),
            span,
        ));
    }
    Ok(decode_body(&body, charset))
}

/// Builds the client every `network` call uses. A client that cannot be built
/// is a `Runtime` error rather than a panic: a Redblue program must not be able
/// to abort the process.
#[cfg(not(target_arch = "wasm32"))]
fn network_client(span: Span) -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(NETWORK_TIMEOUT_SECS))
        .connect_timeout(std::time::Duration::from_secs(NETWORK_CONNECT_TIMEOUT_SECS))
        .build()
        .map_err(|e| Error::Runtime(format!("Cannot create the HTTP client: {}", e), span))
}

/// The WebAssembly playground has no threads, so `reqwest`'s blocking client —
/// which is compiled out of that target entirely — cannot be built there. The
/// two `network` builtins answer with a clean `Runtime` error instead, naming
/// what is missing and what to use instead. Nothing else about them changes:
/// same names, same arity, same argument-type refusals, same `Error::Runtime`
/// shape. Only the transport differs, and the transport is the whole of what a
/// playground cannot have.
#[cfg(target_arch = "wasm32")]
fn network_refused(call: &str, span: Span) -> Error {
    Error::Runtime(
        format!(
            "network.{call} is not available in the WebAssembly playground: it has no \
             threads to block on. Use the native rb binary, or run the program on a host \
             that can reach the network."
        ),
        span,
    )
}

/// Maps a blocking-I/O worker failure to a runtime error that names where the
/// call actually stopped instead of blaming the HTTP request for a queue wait
/// or for a worker panic/cancellation.
#[cfg(not(target_arch = "wasm32"))]
fn network_worker_error(call: &str, error: crate::scheduler::TaskError, span: Span) -> Error {
    use crate::scheduler::TaskError;

    match error {
        TaskError::PoolBusy => Error::Runtime(
            format!("network.{call} could not start: all blocking I/O worker slots are busy"),
            span,
        ),
        TaskError::Timeout => Error::Runtime(
            format!("network.{call} timed out waiting for the blocking I/O worker: {error}"),
            span,
        ),
        TaskError::Cancelled => Error::Runtime(
            format!("network.{call} blocking I/O worker was cancelled"),
            span,
        ),
        TaskError::Panicked(message) => Error::Runtime(
            format!("network.{call} blocking I/O worker panicked: {message}"),
            span,
        ),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn network_get(url: &str, span: Span) -> Result<Value> {
    let owned = url.to_string();
    let wait = Some(std::time::Duration::from_secs(
        NETWORK_TIMEOUT_SECS.saturating_add(NETWORK_COMPLETION_GRACE_SECS),
    ));
    match run_blocking_io(move || network_get_blocking(&owned, span), wait) {
        Ok(result) => result,
        Err(error) => Err(network_worker_error("get", error, span)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn network_get_blocking(url: &str, span: Span) -> Result<Value> {
    let client = network_client(span)?;
    let response = client
        .get(url)
        .send()
        .map_err(|e| Error::Runtime(format!("HTTP request failed: {}", e), span))?;
    let charset = response_charset(response.headers());
    bounded_text(response, charset.as_deref(), "get", span).map(Value::Text)
}

#[cfg(target_arch = "wasm32")]
fn network_get(_url: &str, span: Span) -> Result<Value> {
    Err(network_refused("get", span))
}

#[cfg(not(target_arch = "wasm32"))]
fn network_post(url: &str, data: &str, span: Span) -> Result<Value> {
    let owned_url = url.to_string();
    let owned_data = data.to_string();
    let wait = Some(std::time::Duration::from_secs(
        NETWORK_TIMEOUT_SECS.saturating_add(NETWORK_COMPLETION_GRACE_SECS),
    ));
    match run_blocking_io(
        move || network_post_blocking(&owned_url, &owned_data, span),
        wait,
    ) {
        Ok(result) => result,
        Err(error) => Err(network_worker_error("post", error, span)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn network_post_blocking(url: &str, data: &str, span: Span) -> Result<Value> {
    let client = network_client(span)?;
    let response = client
        .post(url)
        .body(data.to_string())
        .send()
        .map_err(|e| Error::Runtime(format!("HTTP request failed: {}", e), span))?;
    let charset = response_charset(response.headers());
    bounded_text(response, charset.as_deref(), "post", span).map(Value::Text)
}

#[cfg(target_arch = "wasm32")]
fn network_post(_url: &str, _data: &str, span: Span) -> Result<Value> {
    Err(network_refused("post", span))
}

/// Parses a JSON document for a caller outside the runtime, such as the
/// self-updater. The runtime's own reader is reused so there is one definition
/// of what valid JSON is; the error is reduced to its message because a caller
/// reading a GitHub response has no source span to attach.
pub(crate) fn parse_json_document(json: &str) -> std::result::Result<Value, String> {
    parse_json(json, Span::unknown()).map_err(|error| error.message().to_string())
}

/// The deepest JSON container nesting the reader will follow. A remote body
/// (such as a GitHub release response) is untrusted, and the recursive reader
/// would otherwise exhaust the stack on a body made of many `[`/`{`.
const MAX_JSON_DEPTH: usize = 128;

fn parse_json(json: &str, span: Span) -> Result<Value> {
    parse_json_at(json, span, 0)
}

fn parse_json_at(json: &str, span: Span, depth: usize) -> Result<Value> {
    if depth > MAX_JSON_DEPTH {
        return Err(Error::Runtime(
            format!("Invalid JSON: nesting exceeds the {MAX_JSON_DEPTH}-level limit"),
            span,
        ));
    }
    let json = json.trim();
    if json.starts_with('{') {
        parse_json_object(json, span, depth)
    } else if json.starts_with('[') {
        parse_json_array(json, span, depth)
    } else if json.starts_with('"') {
        Ok(Value::Text(parse_json_string(json, span)?))
    } else if json == "null" {
        Ok(Value::Nothing())
    } else if json == "true" {
        Ok(Value::YesNo(true))
    } else if json == "false" {
        Ok(Value::YesNo(false))
    } else {
        match json.parse::<f64>() {
            Ok(n) => Value::number(n, span),
            Err(_) => Err(Error::Runtime(format!("Invalid JSON: {}", json), span)),
        }
    }
}

/// Reads four hex digits of a `\uXXXX` escape starting at `at`, which is the
/// index of the escape's first digit.
fn json_hex4(chars: &[char], at: usize, span: Span) -> Result<u32> {
    let mut value = 0u32;
    for offset in 0..4 {
        let digit = chars
            .get(at + offset)
            .and_then(|c| c.to_digit(16))
            .ok_or_else(|| {
                Error::Runtime(
                    "Invalid JSON escape: '\\u' needs four hex digits".to_string(),
                    span,
                )
            })?;
        value = value * 16 + digit;
    }
    Ok(value)
}

/// Decodes the `\uXXXX` escape whose backslash is at `at`, returning the
/// character and the index just past it. A character outside the Basic
/// Multilingual Plane is written as a surrogate pair, and a half of one is an
/// error rather than a replacement character.
fn decode_json_unicode_escape(chars: &[char], at: usize, span: Span) -> Result<(char, usize)> {
    let unpaired = || {
        Error::Runtime(
            "Invalid JSON escape: unpaired surrogate in '\\u' escape".to_string(),
            span,
        )
    };
    let first = json_hex4(chars, at + 2, span)?;
    match first {
        0xD800..=0xDBFF => {
            if chars.get(at + 6) != Some(&'\\') || chars.get(at + 7) != Some(&'u') {
                return Err(unpaired());
            }
            let second = json_hex4(chars, at + 8, span)?;
            if !(0xDC00..=0xDFFF).contains(&second) {
                return Err(unpaired());
            }
            let combined = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
            Ok((char::from_u32(combined).ok_or_else(unpaired)?, at + 12))
        }
        0xDC00..=0xDFFF => Err(unpaired()),
        _ => Ok((
            char::from_u32(first)
                .ok_or_else(|| Error::Runtime("Invalid JSON escape".to_string(), span))?,
            at + 6,
        )),
    }
}

/// Parses CSV the way the format spells itself: a field whose first character
/// is `"` is quoted, and inside a quoted field a comma, a newline and `""` are
/// data rather than structure. A bare field keeps its old meaning — trimmed of
/// surrounding whitespace — because that is what the language shipped.
///
/// Rows may be ragged: each row is returned with the cells it actually has, so
/// a short row is a short row rather than an error.
fn parse_csv(text: &str, span: Span) -> Result<Value> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let chars: Vec<char> = text.chars().collect();
    let mut rows: Vec<Value> = Vec::new();
    let mut row: Vec<Value> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut was_quoted = false;
    let mut quote_closed = false;
    let mut at_field_start = true;
    let mut index = 0;

    while index < chars.len() {
        let c = chars[index];
        if in_quotes {
            if c == '"' && chars.get(index + 1) == Some(&'"') {
                field.push('"');
                index += 2;
                continue;
            }
            if c != '"' {
                field.push(c);
                index += 1;
                continue;
            }
            in_quotes = false;
            quote_closed = true;
            index += 1;
            continue;
        }
        if quote_closed {
            // Whatever sits between the closing quote and the separator is not
            // part of the field: the quote already said where the field ends.
            if c == ',' || c == '\n' || c == '\r' {
                quote_closed = false;
            } else {
                index += 1;
                continue;
            }
        }
        match c {
            '"' if at_field_start => {
                in_quotes = true;
                was_quoted = true;
                at_field_start = false;
            }
            ',' | '\n' | '\r' => {
                let cell = if was_quoted {
                    field.clone()
                } else {
                    field.trim().to_string()
                };
                row.push(Value::Text(cell));
                field.clear();
                was_quoted = false;
                at_field_start = true;
                if c != ',' {
                    // A lone CR and the CR of a CRLF pair both end the row, so a
                    // file written on either platform reads the same.
                    if c == '\r' && chars.get(index + 1) == Some(&'\n') {
                        index += 1;
                    }
                    rows.push(Value::list(std::mem::take(&mut row)));
                }
            }
            _ => {
                field.push(c);
                at_field_start = false;
            }
        }
        index += 1;
    }

    if in_quotes {
        return Err(Error::Runtime(
            "Invalid CSV: unterminated quoted field".to_string(),
            span,
        ));
    }
    if at_field_start && row.is_empty() {
        // The text ended on a row separator, so there is no trailing empty row
        // — and empty text has no rows at all.
        return Ok(Value::list(rows));
    }
    let cell = if was_quoted {
        field.clone()
    } else {
        field.trim().to_string()
    };
    row.push(Value::Text(cell));
    rows.push(Value::list(row));
    Ok(Value::list(rows))
}

fn parse_json_object(json: &str, span: Span, depth: usize) -> Result<Value> {
    let json = json.trim();
    if !json.starts_with('{') || !json.ends_with('}') {
        return Err(Error::Runtime("Invalid JSON object".to_string(), span));
    }
    let mut map = crate::value::Fields::new();
    let content = &json[1..json.len() - 1];
    if content.trim().is_empty() {
        return Ok(Value::record(map));
    }
    for pair in split_json_pairs(content) {
        let Some((key_text, value_text)) = split_json_pair(pair) else {
            // A pair with no colon is malformed input, not a pair to skip: it
            // used to vanish and leave a record that was missing its field.
            if !pair.trim().is_empty() {
                return Err(Error::Runtime(
                    "Invalid JSON object: expected 'key: value'".to_string(),
                    span,
                ));
            }
            continue;
        };
        let key = parse_json_string(key_text.trim(), span)?;
        let value = parse_json_at(value_text.trim(), span, depth + 1)?;
        map.insert(key, value);
    }
    Ok(Value::record(map))
}

fn parse_json_array(json: &str, span: Span, depth: usize) -> Result<Value> {
    let json = json.trim();
    if !json.starts_with('[') || !json.ends_with(']') {
        return Err(Error::Runtime("Invalid JSON array".to_string(), span));
    }
    let content = &json[1..json.len() - 1];
    if content.trim().is_empty() {
        return Ok(Value::list(Vec::new()));
    }
    let mut items = Vec::new();
    for item in split_json_elements(content) {
        items.push(parse_json_at(item, span, depth + 1)?);
    }
    Ok(Value::list(items))
}

fn parse_json_string(json: &str, span: Span) -> Result<String> {
    let json = json.trim();
    if !json.starts_with('"') || !json.ends_with('"') || json.len() < 2 {
        return Err(Error::Runtime("Invalid JSON string".to_string(), span));
    }
    let chars: Vec<char> = json[1..json.len() - 1].chars().collect();
    let mut result = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' {
            result.push(chars[i]);
            i += 1;
            continue;
        }
        let escape = *chars.get(i + 1).ok_or_else(|| {
            Error::Runtime(
                "Invalid JSON escape: string ends with '\\'".to_string(),
                span,
            )
        })?;
        match escape {
            'n' => result.push('\n'),
            't' => result.push('\t'),
            'r' => result.push('\r'),
            'b' => result.push('\u{8}'),
            'f' => result.push('\u{c}'),
            '"' => result.push('"'),
            '\\' => result.push('\\'),
            'u' => {
                let (character, next) = decode_json_unicode_escape(&chars, i, span)?;
                result.push(character);
                i = next;
                continue;
            }
            other => {
                return Err(Error::Runtime(
                    format!("Invalid JSON escape: '\\{}'", other),
                    span,
                ))
            }
        }
        i += 2;
    }
    Ok(result)
}

/// Escapes `text` for a JSON string body: the quote, the backslash and every
/// control character that JSON requires be written as an escape.
///
/// `pub(crate)` because the REPL's own JSON printer writes the same document
/// and must escape it the same way: two escapers would be two answers to what
/// a text with a quote in it looks like in JSON.
pub(crate) fn json_escape_text(text: &str) -> String {
    let mut result = String::from("\"");
    for c in text.chars() {
        match c {
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            '\u{8}' => result.push_str("\\b"),
            '\u{c}' => result.push_str("\\f"),
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            other => {
                if (other as u32) < 0x20 {
                    result.push_str(&format!("\\u{:04x}", other as u32));
                } else {
                    result.push(other);
                }
            }
        }
    }
    result.push('"');
    result
}

/// Returns the byte index just past the closing quote of the JSON string that
/// starts at `start`, or `None` when the string is unterminated.
///
/// This is the one place that decides where a quoted JSON string ends. Both
/// object-member splitters use it, so an escape rule can never drift between
/// them again: a `:` or `,` is data while this scanner is inside a string.
fn scan_json_string(content: &str, start: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut index = start + 1;
    let mut escaped = false;
    while let Some(&byte) = bytes.get(index) {
        if escaped {
            // The previous backslash consumed this byte, so a quote here
            // closes the string even when it follows a literal `\\`.
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

/// Returns the next `(byte_index, char)` in `content` that is outside a quoted
/// JSON string, starting the search at `from`.
fn next_json_structural(content: &str, from: usize) -> Option<(usize, char)> {
    let mut index = from;
    while index < content.len() {
        let c = content[index..].chars().next()?;
        if c == '"' {
            index = scan_json_string(content, index)?;
            continue;
        }
        return Some((index, c));
    }
    None
}

fn split_json_pairs(content: &str) -> Vec<&str> {
    let mut pairs = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let mut index = 0;
    while let Some((i, c)) = next_json_structural(content, index) {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => {
                pairs.push(&content[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
        index = i + c.len_utf8();
    }
    if start < content.len() {
        pairs.push(&content[start..]);
    }
    pairs
}

/// Splits a JSON object member at the first colon outside a quoted key.
///
/// `splitn(2, ':')` split inside a key like `"a:b"`, so a valid document whose
/// key contains a colon was refused as an invalid JSON string. The key is a
/// JSON string, so every `:` inside it is data; only the first colon after the
/// closing quote separates the key from its value.
fn split_json_pair(pair: &str) -> Option<(&str, &str)> {
    let mut index = 0;
    while let Some((i, c)) = next_json_structural(pair, index) {
        if c == ':' {
            return Some((&pair[..i], &pair[i + 1..]));
        }
        index = i + c.len_utf8();
    }
    None
}

fn split_json_elements(content: &str) -> Vec<&str> {
    split_json_pairs(content)
}

/// Writes `value` as JSON, on one line, or refuses an opaque deque.
///
/// `pub(crate)` because the REPL's `.json` command prints the same document:
/// one writer means the REPL and `json.stringify` cannot disagree about what
/// a value looks like in JSON. A deque has no JSON form, and writing `null`
/// for one would say it is `nothing`, so it is refused instead.
pub(crate) fn json_stringify(value: &Value) -> std::result::Result<String, String> {
    value.with_kind(|kind| match kind {
        ValueKind::Nothing => Ok("null".to_string()),
        ValueKind::YesNo(b) => {
            if *b {
                Ok("true".to_string())
            } else {
                Ok("false".to_string())
            }
        }
        ValueKind::Number(n) => {
            // JSON has no literal for a number that is not finite, so it is
            // written as `null`, which is what every JSON writer emits for one.
            // No Redblue program can reach this branch: see SPEC.md.
            if !n.is_finite() {
                Ok("null".to_string())
            } else if n.fract() == 0.0 && n.abs() < 1e15 {
                Ok(format!("{}", *n as i64))
            } else {
                Ok(format!("{}", n))
            }
        }
        ValueKind::Text(s) => Ok(json_escape_text(s.as_str())),
        ValueKind::List(items) => {
            let elements = items
                .iter()
                .map(json_stringify)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(format!("[{}]", elements.join(", ")))
        }
        ValueKind::Record(fields) => {
            let mut pairs = Vec::with_capacity(fields.len());
            for (key, field) in fields.iter() {
                pairs.push(format!(
                    "{}: {}",
                    json_escape_text(key),
                    json_stringify(field)?
                ));
            }
            Ok(format!("{{{}}}", pairs.join(", ")))
        }
        ValueKind::Function(_) => Ok("null".to_string()),
        ValueKind::Builtin(_) => Ok("null".to_string()),
        ValueKind::Object(object) if object.name == "deque" => Err(
            "JSON has no literal for a deque, and null would say 'nothing' about a \
             value that is not nothing"
                .to_string(),
        ),
        ValueKind::Object(object) => match crate::path::object_text(&object.name, &object.fields) {
            Some(text) => Ok(json_escape_text(text)),
            None => Ok("null".to_string()),
        },
        ValueKind::Date(date) => Ok(json_escape_text(&crate::value::date_text(**date))),
        ValueKind::Duration(duration) => Ok(format!("{}", duration.as_seconds_f64())),
        // A decimal is written as an unquoted JSON number, using its exact
        // base-10 text. JSON numbers have no fixed precision, so nothing is
        // rounded on the way out.
        ValueKind::Decimal(decimal) => Ok(decimal.to_string()),
        ValueKind::BigInt(bigint) => Ok(bigint.to_string()),
        ValueKind::Weak(_) => Err(
            "JSON has no literal for a weak reference, and null would say 'nothing' about a \
             value that is not nothing"
                .to_string(),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// JSON has no literal for a number that is not finite. A host program
    /// embedding Redblue can still build one through the public `Value`, so the
    /// writer has to answer for it, and `null` is the answer every JSON writer
    /// gives. SPEC.md states this.
    #[test]
    fn edge_json_writes_a_number_that_is_not_finite_as_null() {
        for (value, what) in [
            (f64::NAN, "NaN"),
            (f64::INFINITY, "infinity"),
            (f64::NEG_INFINITY, "negative infinity"),
        ] {
            assert_eq!(
                json_stringify(&Value::Number(value)).unwrap(),
                "null",
                "{} must be written as null, not as a JSON number",
                what
            );
        }
        // The widest finite numbers are numbers, and must not be nulled.
        for finite in [f64::MAX, f64::MIN, f64::MIN_POSITIVE, 0.0, -0.0, 1.5] {
            let written = json_stringify(&Value::Number(finite)).unwrap();
            assert_ne!(written, "null", "{} should still be written", finite);
        }
        assert_eq!(json_stringify(&Value::Number(42.0)).unwrap(), "42");
        assert_eq!(json_stringify(&Value::Number(1.5)).unwrap(), "1.5");
    }

    /// A weak reference is neither a boolean nor JSON `null`, and serializing
    /// it must not depend on whether its target happens to be alive. Both a
    /// live and a dead weak handle are refused, naming the weak value.
    #[test]
    fn edge_json_refuses_a_weak_reference_while_live_and_after_the_target_drops() {
        let target = Value::Text("target".to_string());
        let weak = target.downgrade().expect("text is heap-backed");
        assert!(weak.is_alive(), "the target starts alive");
        let live = Value::Weak(weak.clone());
        let error = json_stringify(&live).expect_err("a live weak must be refused, not written");
        assert!(
            error.contains("weak"),
            "the live-weak refusal must name the weak value: {error}"
        );

        drop(target);
        assert!(!weak.is_alive(), "dropping the last owner frees the target");
        let dead = Value::Weak(weak);
        let error = json_stringify(&dead).expect_err("a dead weak must be refused, not written");
        assert!(
            error.contains("weak"),
            "the dead-weak refusal must name the weak value: {error}"
        );
    }

    /// A bounded read holds at most `limit + 1` bytes, so a caller can see that
    /// the body did not fit without ever holding the rest of it.
    #[test]
    fn edge_a_body_larger_than_the_limit_is_cut_off_one_byte_past_it() {
        let body = vec![b'x'; 100];
        let read = read_body_bounded(std::io::Cursor::new(&body), 10)
            .expect("a cursor cannot fail to read");
        assert_eq!(
            read.len(),
            11,
            "a read bounded to 10 bytes must return 11: the ten it may keep and the one \
             byte that says there was more"
        );
        assert!(
            read.iter().all(|byte| *byte == b'x'),
            "the bytes that do come back must be the body's own, not padding"
        );
    }

    /// A body that fits exactly is not a body that was cut off: the boundary is
    /// `> limit`, and an off-by-one here would refuse a body of exactly the
    /// documented size.
    #[test]
    fn edge_a_body_exactly_at_the_limit_is_not_cut_off() {
        let body = vec![b'y'; 10];
        let read =
            read_body_bounded(std::io::Cursor::new(&body), 10).expect("a cursor cannot fail");
        assert_eq!(
            read.len(),
            10,
            "a body of exactly the limit fits, so nothing is held back"
        );
        assert_eq!(read, body, "a body that fits must be returned unchanged");
    }

    /// Nothing at all is a legitimate body, and a limit of zero is a legitimate
    /// limit: neither is a panic, and neither is an error.
    #[test]
    fn edge_an_empty_body_and_a_zero_limit_read_as_empty() {
        let empty = read_body_bounded(std::io::Cursor::new(Vec::<u8>::new()), 10)
            .expect("an empty body is not a failure");
        assert!(
            empty.is_empty(),
            "an empty body must read as no bytes, got {empty:?}"
        );
        let nothing_fits =
            read_body_bounded(std::io::Cursor::new(vec![b'z'; 4]), 0).expect("zero is a limit");
        assert_eq!(
            nothing_fits,
            vec![b'z'],
            "with a limit of zero the one byte that says `there was more` is all that is held"
        );
    }

    /// The cap `network.get` and `network.post` use is published, positive, and
    /// small enough to be a cap rather than a formality.
    #[test]
    fn edge_the_network_body_cap_is_published_and_bounded() {
        const {
            assert!(
                NETWORK_MAX_BODY_BYTES > 0,
                "a body cap of zero would refuse every response"
            );
            assert!(
                NETWORK_MAX_BODY_BYTES <= 64 * 1024 * 1024,
                "a cap past 64 MiB does not bound a hostile body usefully"
            );
            assert!(
                NETWORK_MAX_BODY_BYTES > 64 * 1024,
                "a cap below 64 KiB would refuse an ordinary page"
            );
        }

        // The published constant is the one in force: a body one byte past it
        // comes back as exactly the limit plus one, never as the whole body.
        let oversized = vec![b'a'; NETWORK_MAX_BODY_BYTES + 5];
        let read = read_body_bounded(std::io::Cursor::new(oversized), NETWORK_MAX_BODY_BYTES)
            .expect("a cursor cannot fail");
        assert_eq!(
            read.len(),
            NETWORK_MAX_BODY_BYTES + 1,
            "the cap must be the published one, and must never hold the whole body"
        );
    }

    /// A body one byte past the cap is refused by `bounded_text` with a
    /// catchable `Runtime` error naming the call and the limit, and the error
    /// keeps the source span. A body of exactly the cap still succeeds.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_a_body_past_the_network_cap_is_refused_with_a_runtime_error() {
        let span = Span::new(12, 34);
        let oversized = vec![b'a'; NETWORK_MAX_BODY_BYTES + 1];
        let error = bounded_text(std::io::Cursor::new(oversized), None, "get", span)
            .expect_err("a body one byte past the cap must be refused");
        assert!(
            matches!(error, Error::Runtime(_, _)),
            "the refusal must be a catchable Runtime error, got {error:?}"
        );
        assert_eq!(
            error.span().map(|s| (s.line, s.column)),
            Some((12, 34)),
            "the refusal must keep the call's source span"
        );
        let message = error.to_string();
        assert!(
            message.contains(&NETWORK_MAX_BODY_BYTES.to_string())
                && message.contains("network.get")
                && message.contains("larger than"),
            "the refusal must name network.get and the {NETWORK_MAX_BODY_BYTES}-byte limit, got {message}"
        );

        let exact = vec![b'b'; NETWORK_MAX_BODY_BYTES];
        let text = bounded_text(std::io::Cursor::new(exact), None, "post", span)
            .expect("a body of exactly the cap must still be returned");
        assert_eq!(
            text.len(),
            NETWORK_MAX_BODY_BYTES,
            "a body at the cap must come back whole"
        );
        assert!(
            text.bytes().all(|byte| byte == b'b'),
            "the body at the cap must not be truncated or altered"
        );
    }

    /// A reader that fails mid-body is reported as a catchable `Runtime` error
    /// carrying the source span, naming the failed read rather than panicking
    /// or returning partial text.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_a_reader_failure_is_reported_as_a_catchable_runtime_error() {
        struct FailingReader;

        impl std::io::Read for FailingReader {
            fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("connection dropped"))
            }
        }

        let span = Span::new(5, 6);
        let error = bounded_text(FailingReader, None, "post", span)
            .expect_err("a reader failure must not return a partial body");
        assert!(
            matches!(error, Error::Runtime(_, _)),
            "a read failure must be a catchable Runtime error, got {error:?}"
        );
        assert_eq!(
            error.span().map(|s| (s.line, s.column)),
            Some((5, 6)),
            "the read failure must keep the call's source span"
        );
        let message = error.to_string();
        assert!(
            message.contains("Failed to read response") && message.contains("connection dropped"),
            "the error must name the failed read and its cause, got {message}"
        );
    }

    /// A server-declared charset is honoured when decoding the bounded body,
    /// and the header parser reaches it from a real `Content-Type` value. The
    /// same bytes without a charset (or with an unknown label) fall back to
    /// UTF-8 with replacement characters, as `Response::text` did.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_a_declared_charset_is_honoured_when_decoding_a_bounded_body() {
        let span = Span::new(1, 1);
        let latin1 = [b'c', b'a', b'f', 0xE9];

        let decoded = bounded_text(
            std::io::Cursor::new(latin1),
            Some("iso-8859-1"),
            "get",
            span,
        )
        .expect("latin-1 is a known encoding");
        assert_eq!(
            decoded, "caf\u{e9}",
            "a declared ISO-8859-1 body must decode 0xE9 as é, not U+FFFD"
        );

        let fallback = bounded_text(std::io::Cursor::new(latin1), None, "get", span)
            .expect("invalid UTF-8 without a charset is replaced, not refused");
        assert_eq!(
            fallback, "caf\u{fffd}",
            "no declared charset falls back to UTF-8 with replacement characters"
        );

        let unknown = bounded_text(
            std::io::Cursor::new(latin1),
            Some("not-a-real-charset"),
            "get",
            span,
        )
        .expect("an unknown charset label falls back rather than failing");
        assert_eq!(
            unknown, "caf\u{fffd}",
            "an unknown charset label must fall back to UTF-8 lossy"
        );

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("text/html; charset=\"ISO-8859-1\""),
        );
        assert_eq!(
            response_charset(&headers).as_deref(),
            Some("ISO-8859-1"),
            "the charset must be read from the response Content-Type header"
        );
        let mut plain = reqwest::header::HeaderMap::new();
        plain.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        assert_eq!(
            response_charset(&plain),
            None,
            "a Content-Type without a charset declares none"
        );
        assert_eq!(
            charset_from_content_type("text/plain; charset=windows-1252"),
            Some("windows-1252".to_string()),
            "an unquoted charset parameter must be parsed too"
        );
        assert_eq!(
            charset_from_content_type(r#"text/plain; foo="a;charset=utf-16"; charset=utf-8"#),
            Some("utf-8".to_string()),
            "a `;` inside a quoted parameter value must not start a new parameter, so the \
             charset named inside `foo` is not the one read"
        );
        assert_eq!(
            charset_from_content_type(r#"text/plain; foo="a;charset=utf-16""#),
            None,
            "a charset spelled inside a quoted parameter value declares nothing"
        );
        // A quoted-pair is a backslash and the character it escapes, so `\\` is
        // a literal backslash and `\"` is a literal quote that does not close
        // the parameter value. Without the escape branch the third backslash
        // would be ignored and the `"` after it would end the quote early,
        // exposing the `;charset=utf-16` inside the value as a real parameter.
        assert_eq!(
            charset_from_content_type(r#"text/plain; foo="a\\\";charset=utf-16"; charset=utf-8"#),
            Some("utf-8".to_string()),
            "an escaped quote must not close a quoted parameter, so the `;charset` it hides is \
             not read and the real `charset` after the value is"
        );
        // An unterminated quote runs to the end of the value: the scanner never
        // sees a closing `"`, so nothing inside it may be read as a parameter.
        assert_eq!(
            charset_from_content_type(r#"text/plain; foo="oops; charset=utf-8"#),
            None,
            "an unterminated quoted parameter must not resurrect the charset spelled inside it"
        );
        assert_eq!(
            charset_from_content_type(r#"text/plain; charset=utf-8; foo="oops"#),
            Some("utf-8".to_string()),
            "an unterminated quote at the end of the value must not discard a charset that was \
             already complete"
        );
        // An empty parameter value names no encoding, and must not stop the
        // scan: the next `charset` parameter is the one that counts.
        assert_eq!(
            charset_from_content_type(r#"text/plain; charset="""#),
            None,
            "an empty quoted charset declares nothing"
        );
        assert_eq!(
            charset_from_content_type(r#"text/plain; charset=""; charset=utf-8"#),
            Some("utf-8".to_string()),
            "an empty charset must be skipped rather than returned or treated as the answer"
        );
    }

    /// A host program embedding Redblue can build a `Value::Number` that is
    /// not finite even though no source program can: `0 / 0` is refused as
    /// division by zero before it ever reaches a list. A byte list holding one
    /// is still refused by name rather than cast — `NaN as u8` is `0`, which
    /// would silently put a zero byte where the caller asked for a number.
    #[test]
    fn edge_bytes_refuses_a_non_finite_element() {
        let span = Span::new(1, 1);
        for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let buffer = Value::list(vec![Value::Number(number)]);
            let error = bytes_read(
                span,
                "bytes.read_u8",
                1,
                true,
                &[buffer, Value::Number(0.0)],
            )
            .expect_err("a non-finite number has no bits to pack as a byte");
            let message = error.to_string();
            assert!(
                message.contains("bytes.read_u8") && message.contains("not a byte (0 to 255)"),
                "the refusal for {number} should name the call and the byte range, got {message}"
            );
        }
        // The same guard admits a finite whole byte through the same path.
        let ok = bytes_read(
            span,
            "bytes.read_u8",
            1,
            true,
            &[Value::list(vec![Value::Number(255.0)]), Value::Number(0.0)],
        )
        .expect("255 is a byte");
        assert_eq!(ok, Value::Number(255.0));
    }

    /// The duplicate-key check stores candidates in a hash bucket. A bucket
    /// with more than one entry must compare each candidate by equality rather
    /// than refusing every later key that happens to share the hash. The hash
    /// is supplied here so the collision is forced instead of waiting for a
    /// real 64-bit collision.
    #[test]
    fn edge_a_hash_collision_does_not_refuse_two_distinct_keys() {
        let constant_hash = |_: &Value| Ok(0);
        let distinct = Value::list(vec![
            Value::list(vec![Value::Text("a".to_string()), Value::Number(1.0)]),
            Value::list(vec![Value::Text("b".to_string()), Value::Number(2.0)]),
        ]);
        let pairs =
            collection_pairs_with_hash(Span::new(1, 1), &distinct, "a counter", constant_hash)
                .expect("two distinct keys must survive sharing one hash bucket");
        assert_eq!(pairs.len(), 2, "both distinct keys must be kept");

        let duplicate = Value::list(vec![
            Value::list(vec![Value::Text("a".to_string()), Value::Number(1.0)]),
            Value::list(vec![Value::Text("a".to_string()), Value::Number(2.0)]),
        ]);
        let error =
            collection_pairs_with_hash(Span::new(1, 1), &duplicate, "a counter", constant_hash)
                .expect_err("equal keys must still be refused inside one hash bucket");
        assert!(
            error.to_string().contains("duplicate key a"),
            "the refusal must name the repeated key, got {error}"
        );
    }

    /// A cache key cannot use the language's `is` for a function: that compares
    /// name, parameters and captured bindings, so two declarations can produce
    /// same-shaped functions with different bodies. A function in a key is
    /// matched by identity, including when it is nested in a list.
    #[test]
    fn edge_lru_cache_keys_function_arguments_by_identity() {
        let _serial = crate::value::cycle_test_lock();
        {
            use crate::value::{CapturedScope, FunctionBody, FunctionValue};

            let function = |name: &str| {
                Value::Function(Box::new(FunctionValue::new(
                    name.to_string(),
                    vec!["x".to_string()],
                    FunctionBody::Statements(Arc::new(Vec::new())),
                    Arc::new(Vec::new()),
                )))
            };
            let first = function("f");
            let second = function("f");
            assert_eq!(
                first, second,
                "the language's `is` treats two same-shaped functions as equal"
            );

            let mut cache = LruCache::new(4);
            cache.insert_entry(
                &[first.clone(), Value::Number(1.0)],
                Value::Number(2.0),
                CapturedScope::new(),
            );
            assert_eq!(
                cache
                    .get_entry(&[second.clone(), Value::Number(1.0)])
                    .map(|entry| entry.value),
                None,
                "a distinct function value must not answer from another's entry"
            );

            cache.insert_entry(
                &[Value::list(vec![first]), Value::Number(1.0)],
                Value::Number(3.0),
                CapturedScope::new(),
            );
            assert_eq!(
                cache
                    .get_entry(&[Value::list(vec![second]), Value::Number(1.0)])
                    .map(|entry| entry.value),
                None,
                "a function nested in a list key is still matched by identity"
            );
        }
        crate::value::collect_cycles();
    }

    /// A clock set before 1970 is the one host state that makes every clock
    /// reading impossible. It must be a `Runtime` error naming the clock, not a
    /// panic — a panic here unwinds the interpreter thread, and the program
    /// that merely asked for the time would lose the process instead of
    /// receiving something it could `catch`.
    ///
    /// The instant is passed in, so the test does not move the machine's clock.
    #[test]
    fn edge_a_clock_before_the_epoch_is_a_runtime_error() {
        let one_second_before = UNIX_EPOCH - Duration::from_secs(1);
        match since_epoch(one_second_before, Span::new(3, 9)) {
            Err(Error::Runtime(message, span)) => {
                assert!(
                    message.contains("clock"),
                    "the message must name the clock, got `{}`",
                    message
                );
                assert_eq!(
                    span,
                    Span::new(3, 9),
                    "the failure must be reported against the call site"
                );
            }
            Ok(since) => panic!("a pre-epoch clock must fail, got {:?}", since),
            other => panic!("expected a Runtime error, got {:?}", other),
        }
        // One tick before the epoch is the closest pre-epoch instant the host
        // clock can represent (100 ns on Windows FILETIME, 1 ns on Unix), so the
        // boundary is tested at its own edge rather than one second away from it.
        let tick = if cfg!(windows) {
            Duration::from_nanos(100)
        } else {
            Duration::from_nanos(1)
        };
        let one_tick_before = UNIX_EPOCH - tick;
        assert!(
            since_epoch(one_tick_before, Span::new(1, 1)).is_err(),
            "one clock tick before the epoch is still before it"
        );
    }

    /// The epoch itself is zero seconds after itself, not an error. The two
    /// tests above and this one are what make the conversion total: the boundary
    /// is exactly where it is stated to be.
    #[test]
    fn the_epoch_boundary_is_accepted_by_the_conversion() {
        assert_eq!(
            since_epoch(UNIX_EPOCH, Span::new(1, 1)).expect("the epoch is an instant"),
            Duration::ZERO,
            "the epoch is zero seconds after itself"
        );
        assert_eq!(
            since_epoch(UNIX_EPOCH + Duration::from_secs(1), Span::new(1, 1))
                .expect("one second after the epoch is an instant"),
            Duration::from_secs(1),
            "one second after the epoch is one second after it"
        );
    }

    /// A timestamp that names no instant is refused rather than saturated. The
    /// saturating `as u64` cast this replaced turned `time.format(1e300)` into
    /// a panic and `time.format(-1)` into `1970-01-01`, which is a wrong answer
    /// dressed as a right one.
    #[test]
    fn edge_a_timestamp_naming_no_instant_is_refused() {
        let span = Span::new(2, 5);
        for (timestamp, what) in [
            (-1e300, "far before any date chrono can name"),
            (1e300, "far after any date"),
            (253_402_300_801.0, "one second past the year 10000"),
            (f64::NAN, "NaN, which is not a number of seconds"),
            (f64::INFINITY, "infinity"),
            (f64::NEG_INFINITY, "negative infinity"),
        ] {
            match seconds_for_format(timestamp, span) {
                Err(Error::Runtime(message, _)) => assert!(
                    message.contains("time.format"),
                    "{} must be refused as a time.format error, got `{}`",
                    what,
                    message
                ),
                Ok(secs) => panic!("{} must be refused, got {} seconds", what, secs),
                other => panic!("{} should be a Runtime error, got {:?}", what, other),
            }
        }
    }

    /// A timestamp before the epoch names a real date, so it is formatted and
    /// not refused. The zero boundary is where the refusal starts, and a
    /// conversion that answered `1970-01-01` for `1969-12-31T23:59:59Z` would
    /// be wrong by a day and never say so.
    #[test]
    fn a_pre_epoch_timestamp_is_a_date_not_an_error() {
        for (timestamp, expected, what) in [
            (-1.0, "1969-12-31", "one second before 1970"),
            (-86_400.0, "1969-12-31", "the whole of 1969-12-31"),
            (-2_208_988_800.0, "1900-01-01", "the start of 1900"),
        ] {
            let secs = seconds_for_format(timestamp, Span::new(1, 1))
                .unwrap_or_else(|e| panic!("{} is a real date, got {:?}", what, e));
            assert_eq!(
                chrono::DateTime::from_timestamp(secs, 0)
                    .unwrap_or_else(|| panic!("{} should be formattable", what))
                    .format("%Y-%m-%d")
                    .to_string(),
                expected,
                "{} should format as the date it names",
                what
            );
        }
    }

    /// A number of seconds `Duration::from_secs_f64` panics on must be refused
    /// before it reaches `thread::sleep`. The red test was a panic in `core` at
    /// `time.rs:962` — "cannot convert float seconds to Duration: value is
    /// either too big or NaN" — which unwound the interpreter thread and
    /// replaced the program's failure with "The interpreter thread stopped
    /// unexpectedly", uncatchable by a Redblue `try`.
    #[test]
    fn edge_a_sleep_the_clock_cannot_wait_is_a_runtime_error() {
        let span = Span::new(4, 12);
        for (seconds, what) in [
            (-1.0, "a negative number of seconds"),
            (-0.5, "a negative fraction of a second"),
            (f64::NEG_INFINITY, "negative infinity"),
            (f64::NAN, "NaN, which is not a number of seconds"),
            (f64::INFINITY, "infinity"),
            (1e20, "a number of seconds no clock can wait"),
            (1e300, "far longer than any clock can wait"),
            (f64::MAX, "the widest finite number"),
        ] {
            match sleep_duration(seconds, span) {
                Err(Error::Runtime(message, _)) => assert!(
                    message.contains("time.sleep"),
                    "{} must be refused as a time.sleep error, got `{}`",
                    what,
                    message
                ),
                Ok(duration) => panic!("{} must be refused, got {:?}", what, duration),
                other => panic!("should be a Runtime error, got {:?}", other),
            }
        }
    }

    /// A sleep `time.sleep` can actually perform is not refused. A zero-second
    /// sleep is the boundary the refusals above sit against, and a fractional
    /// one is a wait that has always worked, so neither may become an error
    /// here — a conversion that answered "you may not sleep" for `0` would
    /// refuse a program that used to run.
    #[test]
    fn a_sleep_within_the_waitable_range_is_accepted() {
        for (seconds, expected, what) in [
            (0.0, Duration::ZERO, "no wait at all"),
            (-0.0, Duration::ZERO, "negative zero is zero"),
            (0.25, Duration::from_millis(250), "a quarter second"),
            (1.5, Duration::from_millis(1500), "a second and a half"),
            (10.0, Duration::from_secs(10), "ten whole seconds"),
        ] {
            assert_eq!(
                sleep_duration(seconds, Span::new(1, 1))
                    .unwrap_or_else(|e| panic!("{} must be waitable, got {:?}", what, e)),
                expected,
                "{} must reach thread::sleep as the duration it names",
                what
            );
        }
    }

    /// `chrono` will parse a year as low as -262143, and the seconds that come
    /// back are ones `time.format` refuses — the two builtins disagreed about
    /// whether the instant existed. A date outside the window both accept is a
    /// `Runtime` error naming `time.unix`, not a number nothing else will take.
    #[test]
    fn edge_a_date_outside_the_window_both_builtins_accept_is_refused() {
        let span = Span::new(1, 1);
        for (text, what) in [
            ("-99999-01-01 00:00:00", "a year past what a date can name"),
            ("-262143-01-01 00:00:00", "the earliest year chrono parses"),
            (
                "-9999-01-01 00:00:00",
                "before the window time.format accepts",
            ),
        ] {
            let date = parse_iso8601(text, "time.unix", span)
                .unwrap_or_else(|error| panic!("{} should parse first, got {:?}", what, error));
            match unix_seconds_for(date, "time.unix", span) {
                Err(Error::Runtime(message, _)) => assert!(
                    message.contains("time.unix"),
                    "{} must be refused as a time.unix error, got `{}`",
                    what,
                    message
                ),
                Ok(secs) => panic!("{} must be refused, got {} seconds", what, secs),
                other => panic!("should be a Runtime error, got {:?}", other),
            }
        }
    }

    /// A date inside the window is a timestamp, and the same instant read back
    /// through `time.format` must name it again. This is what makes the two
    /// builtins agree rather than merely both return a number.
    #[test]
    fn a_date_inside_the_window_round_trips_through_time_format() {
        for (text, expected) in [
            ("1970-01-01 00:00:00", 0_i64),
            ("1969-12-31 23:59:59", -1),
            ("2024-01-15 12:30:00", 1_705_321_800),
            ("9999-12-31 23:59:59", 253_402_300_799),
            ("+10000-01-01 00:00:00", 253_402_300_800),
        ] {
            let date = parse_iso8601(text, "time.unix", Span::new(1, 1))
                .unwrap_or_else(|e| panic!("{} should parse, got {:?}", text, e));
            let seconds = unix_seconds_for(date, "time.unix", Span::new(1, 1))
                .unwrap_or_else(|e| panic!("{} is a real date, got {:?}", text, e));
            assert_eq!(seconds, expected, "{} should count from the epoch", text);
            // The point of the shared window: what `time.unix` produces,
            // `time.format` must accept.
            assert!(
                seconds_for_format(seconds as f64, Span::new(1, 1)).is_ok(),
                "{} must produce a timestamp time.format can read back",
                text
            );
        }
    }

    /// A record whose own field map holds the record itself.
    ///
    /// The language surface copies before writing, so it cannot close a cycle;
    /// this is the same escape hatch phase 153 uses to build one. The whole
    /// test is single-threaded and no map is borrowed across the call.
    ///
    /// `self` is inserted before `when` so that a scan iterating the fields in
    /// insertion order must cross the back-edge before it reaches the value
    /// stored in `when`. With the mix stored first the old recursive walk would
    /// have found it at the top level and never tested the cycle guard at all.
    fn cyclic_record_holding(value: Value) -> Value {
        let record = Value::record(crate::value::Fields::new());
        let fields = match record.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", record.kind()),
        };
        let raw = Shared::as_ptr(fields) as *mut crate::value::Fields;
        // SAFETY: this test is the only thread touching the record and the map
        // is not borrowed across the call.
        unsafe {
            (*raw).insert("self".to_string(), record.clone());
            (*raw).insert("when".to_string(), value);
        }
        record.register_cycle_candidate();
        record
    }

    /// An object whose own field map holds the object itself, with `self`
    /// inserted before the value field for the same reason as the record
    /// helper above.
    fn cyclic_object_holding(value: Value) -> Value {
        let object = Value::object("Node".to_string(), crate::value::Fields::new());
        let fields = match object.kind_ref() {
            Some(ValueKind::Object(inner)) => &inner.fields,
            _ => panic!("expected an object, got {:?}", object.kind()),
        };
        let raw = Shared::as_ptr(fields) as *mut crate::value::Fields;
        // SAFETY: single-threaded test; the shared map is unborrowed here.
        unsafe {
            (*raw).insert("self".to_string(), object.clone());
            (*raw).insert("when".to_string(), value);
        }
        object.register_cycle_candidate();
        object
    }

    /// A heap-backed list whose first item is the list itself and whose second
    /// item is `value`.
    fn cyclic_list_holding(value: Value) -> Value {
        let items = Shared::new_typed(
            vec![Value::Nothing(), value, Value::Nothing()],
            crate::intrusive::TYPE_LIST,
        );
        let list = Value::List(items.clone());
        let raw = Shared::as_ptr(&items) as *mut Vec<Value>;
        // SAFETY: single-threaded test; the shared Vec is mutated only here and
        // the list already owns the same allocation.
        unsafe {
            (&mut *raw)[0] = list.clone();
        }
        list.register_cycle_candidate();
        list
    }

    /// Builds a chain of `depth` one-item lists around `leaf`.
    fn nested_lists(depth: usize, leaf: Value) -> Value {
        let mut value = leaf;
        for _ in 0..depth {
            value = Value::list(vec![value]);
        }
        value
    }

    /// The mixed-kind scan ran before equality comparison and recursed through
    /// record fields, so a self-referential record made `is` descend forever
    /// instead of reaching its refusal. The scan now remembers the pairs it has
    /// entered; the mix inside the cycle must still be found and named.
    #[test]
    fn edge_mixed_kind_scan_terminates_on_a_cyclic_record() {
        let _serial = crate::value::cycle_test_lock();
        {
            let date = Value::Date(Box::new(
                parse_iso8601("2024-01-15 12:30:00", "test", Span::new(1, 1))
                    .expect("a real date must parse"),
            ));
            let left = cyclic_record_holding(date);
            let right = cyclic_record_holding(Value::Number(1.0));

            let error = equality(Span::new(1, 1), left, right, false)
                .expect_err("a date inside a cyclic record compared with a number must be refused");
            let message = match error {
                Error::Runtime(message, _) => message,
                other => panic!("expected a Runtime error, got {other:?}"),
            };
            assert!(
                message.contains("date") && message.contains("number"),
                "the refusal must name both kinds, got `{message}`"
            );

            // Two records that are both self-referential and hold no mix compare
            // equal instead of recursing down the cycle.
            let one = cyclic_record_holding(Value::Number(1.0));
            let also_one = cyclic_record_holding(Value::Number(1.0));
            let equal = equality(Span::new(1, 1), one, also_one, false)
                .expect("two equal cyclic records are comparable");
            assert_eq!(equal, Value::YesNo(true));
        }
        crate::value::collect_cycles();
    }

    /// The same cycle guard through the other two container kinds and through
    /// the membership operator's decimal-only mix scan. The mix sits after the
    /// back-edge in the field/item order, so the scan has to traverse the cycle
    /// first and terminate on the repeated pair before finding it.
    #[test]
    fn edge_mixed_kind_scan_terminates_on_cyclic_object_and_list() {
        let _serial = crate::value::cycle_test_lock();
        {
            let decimal = Value::Decimal(Box::new(
                crate::decimal::Decimal::parse("1.5").expect("a real decimal must parse"),
            ));
            let number = Value::Number(1.5);

            let direct = membership(Span::new(1, 1), &decimal, &number)
                .expect_err("a decimal compared with a number by membership must be refused");
            let direct_message = match direct {
                Error::Runtime(message, _) => message,
                other => panic!("expected a Runtime error, got {other:?}"),
            };
            assert!(
                direct_message.contains("decimal") && direct_message.contains("number"),
                "the refusal must name both kinds, got `{direct_message}`"
            );

            for (shape, left, right) in [
                (
                    "record",
                    cyclic_record_holding(decimal.clone()),
                    cyclic_record_holding(number.clone()),
                ),
                (
                    "object",
                    cyclic_object_holding(decimal.clone()),
                    cyclic_object_holding(number.clone()),
                ),
                (
                    "list",
                    cyclic_list_holding(decimal.clone()),
                    cyclic_list_holding(number.clone()),
                ),
            ] {
                let error = membership(Span::new(1, 1), &left, &right).expect_err(&format!(
                    "a decimal inside a cyclic {shape} compared with a number must be refused"
                ));
                let message = match error {
                    Error::Runtime(message, _) => message,
                    other => panic!("expected a Runtime error for {shape}, got {other:?}"),
                };
                assert!(
                    message.contains("decimal") && message.contains("number"),
                    "{shape} refusal must name both kinds, got `{message}`"
                );
            }
        }
        crate::value::collect_cycles();
    }

    /// The equality walk and the collection hash must agree for values nested
    /// as deeply as the equality walk is tested to survive. A Counter or set
    /// keyed by such a value finds its entry by hash before it compares, so
    /// hashing cannot recurse either.
    #[test]
    fn edge_deep_equal_lists_hash_the_same() {
        let depth = 20_000;
        let left = nested_lists(depth, Value::Number(1.0));
        let right = nested_lists(depth, Value::Number(1.0));
        let different = nested_lists(depth, Value::Number(2.0));
        assert!(
            left == right,
            "a {depth}-deep chain of one-item lists must compare equal"
        );
        assert_eq!(
            group_value_hash(&left).expect("an acyclic chain has a hash"),
            group_value_hash(&right).expect("an acyclic chain has a hash"),
            "equal {depth}-deep values must produce the same collection hash"
        );
        assert!(
            !(left == different),
            "a different leaf at the bottom must make the chains unequal"
        );
        assert_ne!(
            group_value_hash(&left).expect("an acyclic chain has a hash"),
            group_value_hash(&different).expect("an acyclic chain has a hash"),
            "a different leaf at the bottom must change the collection hash"
        );
        // Dropping the deep chains is now iterative too, so cleanup needs no
        // dismantling loop (which would mark cycle candidates as a side effect).
        drop(left);
        drop(right);
        drop(different);
    }

    /// A thousand-element list compared with a 200,000-element one used to
    /// queue one pair per cross product element (~200 million pairs) in the
    /// mixed-kind scan. The repeated scalar kinds are collapsed to one
    /// representative, so the decimal in the unpaired tail is still found in
    /// linear time and named with the number kind.
    #[test]
    fn edge_unequal_large_scalar_lists_find_a_mixed_tail_in_linear_time() {
        let short = Value::list((0..1_000).map(|_| Value::Number(1.0)).collect());
        let mut long_items: Vec<Value> = (0..200_000).map(|_| Value::Number(1.0)).collect();
        long_items.push(Value::Decimal(Box::new(
            crate::decimal::Decimal::parse("1.5").expect("a real decimal must parse"),
        )));
        let long = Value::list(long_items);

        let error = equality(Span::new(1, 1), long, short, false)
            .expect_err("a decimal in the unpaired tail must mix with a number list");
        let message = match error {
            Error::Runtime(message, _) => message,
            other => panic!("expected a Runtime error, got {other:?}"),
        };
        assert!(
            message.contains("decimal") && message.contains("number"),
            "the refusal must name both kinds, got `{message}`"
        );
    }

    /// A tail with many *distinct* container names compares each tail container
    /// against every compatible element of the other list, which is quadratic
    /// in time; past the scan's pair budget it must return a clean `Runtime`
    /// error instead of spinning. Repeated same-kind containers within the
    /// budget are still answered rather than refused.
    #[test]
    fn edge_unpaired_container_scan_reports_a_clean_limit_error() {
        let make = |count: usize| {
            Value::list(
                (0..count)
                    .map(|index| {
                        let mut fields = Fields::new();
                        fields.insert("id".to_string(), Value::Number(index as f64));
                        Value::object(format!("o{index}"), fields)
                    })
                    .collect(),
            )
        };
        let short = make(1_000);
        let long = make(4_000);

        let error = equality(Span::new(1, 1), long, short, false)
            .expect_err("an unpaired container cross product past the budget must fail");
        let message = match error {
            Error::Runtime(message, _) => message,
            other => panic!("expected a Runtime error, got {other:?}"),
        };
        assert!(
            message.contains("too many unpaired elements"),
            "the refusal must name the scan limit, got `{message}`"
        );

        // Repeated same-kind containers stay within the pair budget, so the
        // same shape with fewer unpaired elements is answered, not refused.
        let repeated = |count: usize| {
            Value::list(
                (0..count)
                    .map(|_| Value::list(vec![Value::Number(1.0)]))
                    .collect(),
            )
        };
        let answer = equality(Span::new(1, 1), repeated(1_500), repeated(1_000), false)
            .expect("repeated container kinds within the budget must not hit the limit");
        assert_eq!(answer, Value::YesNo(false));
    }

    /// Two same-kind containers in the unpaired tail are not interchangeable:
    /// the recursive arm descends into their fields, so dropping a repeated-kind
    /// tail container can hide a mixed kind nested inside it. Both a list and a
    /// record tail place the mix in a later same-kind container whose earlier
    /// siblings would have collapsed it away.
    #[test]
    fn edge_same_kind_tail_containers_are_all_scanned_for_mixed_fields() {
        let decimal = || {
            Value::Decimal(Box::new(
                crate::decimal::Decimal::parse("1.5").expect("a real decimal must parse"),
            ))
        };
        let number = || Value::Number(2.0);
        let record = |value: Value| {
            let mut fields = Fields::new();
            fields.insert("a".to_string(), value);
            Value::record(fields)
        };

        let list_tail = Value::list(vec![
            Value::list(vec![Value::Number(1.0)]),
            Value::list(vec![Value::Number(1.0)]),
            Value::list(vec![decimal()]),
        ]);
        let list_other = Value::list(vec![Value::list(vec![number()])]);
        let record_tail = Value::list(vec![
            record(Value::Number(1.0)),
            record(Value::Number(1.0)),
            record(decimal()),
        ]);
        let record_other = Value::list(vec![record(number())]);

        for (shape, left, right) in [
            ("list", list_tail, list_other),
            ("record", record_tail, record_other),
        ] {
            let error = equality(Span::new(1, 1), left, right, false).expect_err(&format!(
                "a decimal inside a same-kind tail {shape} must still be refused"
            ));
            let message = match error {
                Error::Runtime(message, _) => message,
                other => panic!("expected a Runtime error for {shape}, got {other:?}"),
            };
            assert!(
                message.contains("decimal") && message.contains("number"),
                "{shape} refusal must name both kinds, got `{message}`"
            );
        }
    }

    /// A cyclic value must not make the collection hash expand forever: the
    /// walk reports a clean refusal naming the cycle. A value that merely shares
    /// one substructure on two branches is not a cycle and still hashes.
    #[test]
    fn edge_hashes_refuse_cycles_but_allow_shared_substructures() {
        let _serial = crate::value::cycle_test_lock();
        {
            let cycle = cyclic_record_holding(Value::Number(1.0));
            let message = group_value_hash(&cycle)
                .expect_err("a record that contains itself must be refused by the hash walk");
            assert!(
                message.contains("contains itself"),
                "the refusal must say the value contains itself, got `{message}`"
            );

            let shared = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
            let dag = Value::list(vec![shared.clone(), shared]);
            assert!(
                group_value_hash(&dag).is_ok(),
                "the same substructure reached on two branches is not a cycle"
            );
            let twin = Value::list(vec![
                Value::list(vec![Value::Number(1.0), Value::Number(2.0)]),
                Value::list(vec![Value::Number(1.0), Value::Number(2.0)]),
            ]);
            assert_eq!(
                group_value_hash(&dag).expect("a shared substructure hashes"),
                group_value_hash(&twin).expect("an equal twin hashes"),
                "sharing storage must not change the hash"
            );
        }
        crate::value::collect_cycles();
    }
}

/// The `expect` / `assert` builtin must build its failure message with
/// `crate::testing::assertions`, not with a private copy of the wording. The
/// `expect` statement and the bytecode VM already route through that library;
/// a private duplicate here is how the three drift apart.
///
/// The parser turns `expect a to be b` into the `Expect` statement, so this arm
/// is reached through `builtin` directly rather than through a `.rb` file.
#[cfg(test)]
mod module_scope_hash_tests {
    use super::*;
    use crate::parser::Stmt;
    use crate::value::{FunctionBody, FunctionValue};
    use std::sync::Arc;

    fn scoped_function(scope: Option<Arc<CapturedScope>>) -> Value {
        let body: Arc<Vec<Stmt>> = Arc::new(Vec::new());
        let function = FunctionValue::new(
            "f".to_string(),
            Vec::new(),
            FunctionBody::Statements(body),
            Arc::new(Vec::new()),
        );
        let function = match scope {
            Some(scope) => function.with_module_scope(scope),
            None => function,
        };
        Value::Function(Box::new(function))
    }

    /// Module scope equality is handle identity, and the collection hash is
    /// consistent with it even when equal-looking maps were inserted in a
    /// different order.
    #[test]
    fn edge_module_scope_equality_and_hash_are_consistent() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut first = CapturedScope::new();
            first.insert("late".to_string(), Value::Number(7.0));
            first.insert("helper".to_string(), Value::Number(1.0));
            let mut reversed = CapturedScope::new();
            reversed.insert("helper".to_string(), Value::Number(1.0));
            reversed.insert("late".to_string(), Value::Number(7.0));
            let scope = Arc::new(first);
            let reversed_scope = Arc::new(reversed);

            let left = scoped_function(Some(Arc::clone(&scope)));
            let same = scoped_function(Some(Arc::clone(&scope)));
            let other = scoped_function(Some(reversed_scope));
            let plain = scoped_function(None);

            assert_eq!(left, same, "clones sharing a module scope must be equal");
            assert_eq!(
                group_value_hash(&left).expect("a module function has a hash"),
                group_value_hash(&same).expect("a module function has a hash"),
                "equal module functions must have the same collection hash"
            );
            assert_ne!(
                left, other,
                "distinct module scopes are not equal even with the same entries in another order"
            );
            assert_ne!(
                left, plain,
                "an attached module scope is part of a function's identity"
            );
        }
        crate::value::collect_cycles();
    }
}

#[cfg(test)]
mod expect_builtin_tests {
    use super::*;
    use crate::testing::assertions::assert_values_equal;

    fn call(name: &str, args: &[Value]) -> Result<Option<Value>> {
        builtin(Span::new(7, 5), name, args)
    }

    #[test]
    fn the_builtin_prints_the_message_the_assertion_library_builds() {
        for name in ["expect", "assert"] {
            let error = call(name, &[Value::Number(1.0), Value::Number(2.0)])
                .expect_err("1 is not 2, so the assertion must fail");

            let built = assert_values_equal(&Value::Number(2.0), &Value::Number(1.0))
                .expect_err("1 is not 2")
                .to_string();

            match error {
                Error::Runtime(message, span) => {
                    assert_eq!(
                        message, built,
                        "`{}` must report the failure the library builds",
                        name
                    );
                    assert_eq!(
                        span,
                        Span::new(7, 5),
                        "the failure must be reported against the call site"
                    );
                }
                other => panic!("`{}` must fail with a Runtime error, got {:?}", name, other),
            }
        }
    }

    #[test]
    fn the_builtin_accepts_a_matching_pair() {
        for name in ["expect", "assert"] {
            let value = call(
                name,
                &[Value::Text("a".to_string()), Value::Text("a".to_string())],
            )
            .unwrap_or_else(|e| panic!("`{}` must accept equal values, got {}", name, e));
            assert!(
                matches!(value.as_ref().map(Value::kind), Some(ValueKind::Nothing)),
                "`{}` returns nothing, got {:?}",
                name,
                value
            );
        }
    }

    /// The edge cases the argument list can present. Each must be a clean
    /// `Runtime` error naming the problem — never a panic, and never a silent
    /// pass that hides a broken assertion.
    #[test]
    fn edge_the_builtin_reports_its_own_argument_and_type_edges() {
        let too_few =
            call("expect", &[Value::Number(1.0)]).expect_err("one argument is not a pair");
        assert!(
            matches!(&too_few, Error::Runtime(message, _) if message.contains("two arguments")),
            "a missing argument must be named, got {:?}",
            too_few
        );

        // Pairs the assertion must accept.
        for (actual, expected, what) in [
            (Value::Nothing(), Value::Nothing(), "nothing"),
            (Value::Number(0.0), Value::Number(-0.0), "signed zero"),
            (
                Value::Text(String::default()),
                Value::Text(String::default()),
                "empty text",
            ),
            (Value::list(vec![]), Value::list(vec![]), "empty list"),
        ] {
            assert!(
                call("expect", &[actual, expected]).is_ok(),
                "{} compares equal to itself",
                what
            );
        }

        // Pairs it must refuse, each with a named failure.
        for (actual, expected, what) in [
            (
                Value::list(vec![]),
                Value::Text(String::default()),
                "empty list",
            ),
            (
                Value::Text(String::default()),
                Value::list(vec![]),
                "empty text",
            ),
            (Value::YesNo(true), Value::Number(1.0), "yes/no against one"),
            (Value::Nothing(), Value::Number(0.0), "nothing against zero"),
            (
                Value::list(vec![]),
                Value::list(vec![Value::Number(1.0)]),
                "singleton list",
            ),
        ] {
            let failure = call("expect", &[actual.clone(), expected.clone()])
                .expect_err(&format!("{} must be refused", what));
            assert!(
                matches!(&failure, Error::Runtime(message, _) if !message.is_empty()),
                "{} must produce a named failure, got {:?}",
                what,
                failure
            );
        }
    }

    fn runtime_message(error: Error) -> String {
        match error {
            Error::Runtime(message, _) => message,
            other => panic!("expected a Runtime error, got {other:?}"),
        }
    }

    /// An odd number of hex digits is a refusal, and it names the digit that has
    /// no pair rather than only the end of the text.
    #[test]
    fn edge_decode_hex_names_the_unpaired_digit() {
        let message = runtime_message(
            decode_hex(Span::new(1, 1), "486").expect_err("odd length must be refused"),
        );
        assert!(
            message.contains("position 2") && message.contains("position 3"),
            "the unpaired digit and the end must both be named, got `{message}`"
        );
        assert_eq!(
            runtime_message(
                decode_hex(Span::new(1, 1), "48 69").expect_err("space must be refused")
            ),
            "hex.decode: invalid hex digit ' ' at position 2"
        );
    }

    /// Base64 accepts both padding forms and still names the byte that makes it
    /// refuse, so a corrupt payload cannot pass as a shorter one.
    #[test]
    fn edge_decode_base64_accepts_padding_forms_and_names_invalid_bytes() {
        assert_eq!(
            decode_base64(Span::new(1, 1), "aGk=").expect("padded input"),
            vec![104, 105]
        );
        assert_eq!(
            decode_base64(Span::new(1, 1), "aGk").expect("unpadded input"),
            vec![104, 105]
        );
        let message = runtime_message(
            decode_base64(Span::new(1, 1), "aGk*").expect_err("invalid symbol must be refused"),
        );
        assert!(
            message.contains("invalid byte '*'") && message.contains("position 3"),
            "the invalid symbol must be named, got `{message}`"
        );
    }

    /// The shared instant conversion must refuse every value that is not a
    /// finite number, including the `NaN` and infinities a host program can
    /// build through the public `Value` even though the language's source
    /// cannot spell them. Flooring must not turn a non-finite value into a
    /// number by accident.
    #[test]
    fn edge_seconds_for_instant_refuses_non_finite_instants() {
        for (value, what) in [
            (f64::NAN, "NaN"),
            (f64::INFINITY, "infinity"),
            (f64::NEG_INFINITY, "negative infinity"),
        ] {
            let error = seconds_for_instant(value, "time.from_unix", Span::new(1, 1))
                .expect_err("a non-finite instant must be refused");
            match error {
                Error::Runtime(message, span) => {
                    assert!(
                        message.contains("finite") && message.contains("time.from_unix"),
                        "{} must be refused by name and finiteness, got `{}`",
                        what,
                        message
                    );
                    assert_eq!(span, Span::new(1, 1));
                }
                other => panic!("{} should be a Runtime error, got {:?}", what, other),
            }
        }
    }

    /// Every blocking-I/O worker failure has its own actionable wording: a
    /// busy pool, a wait timeout, cancellation, and a worker panic must name
    /// the network call and the worker rather than blaming the HTTP request.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn edge_network_worker_error_maps_worker_failures_to_runtime_with_span() {
        use crate::scheduler::TaskError;

        let span = Span::new(4, 7);
        let check = |call: &str, error: TaskError, expected: &str| {
            let mapped = network_worker_error(call, error, span);
            match mapped {
                Error::Runtime(message, actual_span) => {
                    assert_eq!(message, expected, "unexpected runtime error wording");
                    assert_eq!(actual_span, span, "the source span must be preserved");
                    assert!(
                        !message.contains("HTTP request failed"),
                        "a blocking-I/O worker failure must not blame the HTTP request: `{message}`"
                    );
                }
                other => panic!("expected Error::Runtime, got {other:?}"),
            }
        };

        check(
            "get",
            TaskError::PoolBusy,
            "network.get could not start: all blocking I/O worker slots are busy",
        );
        check(
            "post",
            TaskError::PoolBusy,
            "network.post could not start: all blocking I/O worker slots are busy",
        );
        check(
            "get",
            TaskError::Timeout,
            "network.get timed out waiting for the blocking I/O worker: task timed out waiting for completion",
        );
        check(
            "post",
            TaskError::Timeout,
            "network.post timed out waiting for the blocking I/O worker: task timed out waiting for completion",
        );
        check(
            "get",
            TaskError::Cancelled,
            "network.get blocking I/O worker was cancelled",
        );
        check(
            "post",
            TaskError::Cancelled,
            "network.post blocking I/O worker was cancelled",
        );
        check(
            "get",
            TaskError::Panicked("boom".to_string()),
            "network.get blocking I/O worker panicked: boom",
        );
        check(
            "post",
            TaskError::Panicked("boom".to_string()),
            "network.post blocking I/O worker panicked: boom",
        );
    }

    /// A `files.read` worker failure is surfaced with the call name, the path,
    /// and the worker-pool cause instead of a bare timeout string.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn edge_files_read_worker_error_names_files_read_path_and_pool() {
        use crate::scheduler::TaskError;

        let path = "/tmp/redblue/example.rbl";
        let check = |error: TaskError, expected: &str| {
            let mapped = read_file_through_reactor_with(path, move || Err(error));
            match mapped {
                Err(Error::Io(message)) => {
                    assert_eq!(message, expected, "unexpected files.read error wording");
                    assert!(
                        message.contains("files.read") && message.contains(path),
                        "the error must name both the call and the path: `{message}`"
                    );
                }
                other => panic!("expected Error::Io, got {other:?}"),
            }
        };

        check(
            TaskError::PoolBusy,
            "Failed to read '/tmp/redblue/example.rbl': files.read could not start: all blocking I/O worker slots are busy",
        );
        check(
            TaskError::Timeout,
            "Failed to read '/tmp/redblue/example.rbl': files.read timed out waiting for the blocking I/O worker: task timed out waiting for completion",
        );
        check(
            TaskError::Cancelled,
            "Failed to read '/tmp/redblue/example.rbl': files.read blocking I/O worker was cancelled",
        );
        check(
            TaskError::Panicked("boom".to_string()),
            "Failed to read '/tmp/redblue/example.rbl': files.read blocking I/O worker panicked: boom",
        );
    }

    /// The existing filesystem-error arm of `files.read` still keeps its
    /// original `Failed to read '<path>': <io error>` wording.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn edge_files_read_io_error_keeps_path_prefix() {
        let mapped = read_file_through_reactor_with("missing.rbl", || {
            Ok(Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "No such file or directory",
            )))
        });
        match mapped {
            Err(Error::Io(message)) => assert_eq!(
                message,
                "Failed to read 'missing.rbl': No such file or directory"
            ),
            other => panic!("expected Error::Io, got {other:?}"),
        }
    }
}
