//! Natural English pattern matching: what a `when ... matches` pattern does to
//! a value.
//!
//! One implementation serves both engines. A `when` statement has to mean the
//! same thing whether it is walked as an AST or run from a `.rbc` file, and the
//! only way to keep the two from drifting apart is for there to be one matcher
//! that both call.
//!
//! A pattern is a shape, not an expression. [`match_pattern`] therefore answers
//! a question — did this value fit? — and never raises: a value of the wrong
//! type, a list of the wrong length, a record missing a field are all *misses*,
//! which is what lets an ordered list of arms fall through to the next one.

use crate::parser::Pattern;
use crate::value::{Value, ValueKind};

/// Whether `value` fits `pattern`, collecting the names the pattern binds.
///
/// `bindings` is appended to only on the path where the whole pattern fits: a
/// failed nested match returns `false` and the caller discards whatever the
/// attempt collected, because the arm did not run and nothing it named is in
/// scope.
///
/// The order of the bindings is the order the pattern writes them, which is the
/// order the two engines declare them in, so a program that binds two names can
/// never observe a different order on one engine than on the other.
pub fn match_pattern(
    pattern: &Pattern,
    value: &Value,
    bindings: &mut Vec<(String, Value)>,
) -> bool {
    match pattern {
        Pattern::Number(expected) => match value.kind() {
            // Bit-for-bit equality would refuse a `-0` a program wrote as `0`,
            // and `NaN` is never a value a pattern can name. Numbers are the
            // language's `f64`, so this is the same equality `is` uses.
            ValueKind::Number(found) => *found == *expected,
            _ => false,
        },
        Pattern::Text(expected) => match value.kind() {
            ValueKind::Text(found) => found.as_str() == expected.as_str(),
            _ => false,
        },
        Pattern::YesNo(expected) => match value.kind() {
            ValueKind::YesNo(found) => found == expected,
            _ => false,
        },
        Pattern::Nothing => matches!(value.kind(), ValueKind::Nothing),
        Pattern::Bind(name) => {
            bindings.push((name.clone(), value.clone()));
            true
        }
        Pattern::List { items, rest } => {
            let ValueKind::List(found) = value.kind() else {
                return false;
            };
            if rest.is_none() {
                if found.len() != items.len() {
                    return false;
                }
            } else if found.len() < items.len() {
                return false;
            }
            for (pattern, element) in items.iter().zip(found.iter()) {
                if !match_pattern(pattern, element, bindings) {
                    return false;
                }
            }
            if let Some(name) = rest {
                let tail = found[items.len()..].to_vec();
                bindings.push((name.clone(), Value::list(tail)));
            }
            true
        }
        Pattern::Record { fields } => {
            let ValueKind::Record(found) = value.kind() else {
                return false;
            };
            for (key, pattern) in fields {
                let Some(field) = found.get(key.as_str()) else {
                    return false;
                };
                if !match_pattern(pattern, field, bindings) {
                    return false;
                }
            }
            true
        }
    }
}
