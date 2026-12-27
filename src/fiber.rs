//! Shared shapes and diagnostics for cooperative fibers.
//!
//! `fiber.spawn`, `fiber.yield` and `fiber.resume` are the same surface in both
//! engines, so the handle representation and the refusal wording live here once
//! rather than being written twice and drifting.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::{Error, Span};
use crate::value::{Fields, Value, ValueKind};

/// The module name that spells the fiber primitives.
pub(crate) const MODULE: &str = "fiber";

/// The single field a fiber handle carries.
///
/// A record rather than a new [`Value`] variant: the `Value` variants are the
/// public language shape and adding one would be a language change this phase
/// does not make. A handle is a record whose only field is this hidden name, so
/// an ordinary record such as `{fiber: 1}` is refused by the handle check.
pub(crate) const HANDLE_FIELD: &str = "__fiber_handle";

/// The hidden object type that marks a real fiber handle.
///
/// Redblue source cannot construct an `Object` value, so a hand-written record
/// such as `{__fiber_handle: 0}` cannot pass [`handle_id`]. The identity is in
/// the object's immutable name rather than in its fields: a program can pull
/// the marker out of a handle record with `f.__fiber_handle` and write fields
/// on it with `set marker.id to ...`, but it cannot change the object's name.
/// Encoding the owning VM's token and the fiber id in that name keeps a marker
/// from being retargeted to another fiber or accepted by another VM even though
/// per-VM ids start at zero.
const HANDLE_MARKER_PREFIX: &str = "__fiber_handle_marker:";

/// The most live (spawned but unfinished) fibers one VM may hold at once.
///
/// A bound rather than a guess: without one, a loop that spawns fibers and
/// discards their handles would accumulate one blocked OS thread (tree-walking
/// engine) or one whole VM clone (bytecode engine) per turn with no limit to
/// stop it. Finishing a fiber frees its slot, so a program may spawn any number
/// of fibers one after another; only the live set is capped.
pub(crate) const MAX_LIVE_FIBERS: usize = 16;

/// The most finished fiber ids a VM remembers so a stale handle can answer
/// "finished" once before it becomes an unknown handle.
const MAX_FINISHED_FIBERS: usize = 64;

/// The largest stack the tree-walking engine gives one fiber worker thread.
///
/// `MAX_CALL_DEPTH * STACK_BYTES_PER_CALL` is about 256 MiB of address space per
/// thread, which is too much to reserve once per spawn. A fiber stack is capped
/// here and its call-depth limit is scaled down to match, so recursion inside a
/// fiber still hits a catchable `Limit` instead of overflowing the native stack.
pub(crate) const MAX_FIBER_STACK_BYTES: usize = 16 * 1024 * 1024;

/// Allocates a token that identifies one VM's fiber-handle namespace.
///
/// The token is never printed: a handle renders as `{__fiber_handle: <object>}`,
/// so process-wide allocation order does not leak into program output.
pub(crate) fn next_vm_token() -> usize {
    static NEXT_VM_TOKEN: AtomicUsize = AtomicUsize::new(1);
    NEXT_VM_TOKEN.fetch_add(1, Ordering::Relaxed)
}

/// Finished fiber ids remembered for the "already finished" refusal.
#[derive(Default)]
pub(crate) struct FinishedFibers {
    ids: VecDeque<usize>,
}

impl FinishedFibers {
    pub(crate) fn clear(&mut self) {
        self.ids.clear();
    }

    /// Remembers `id`, dropping the oldest tombstone if the bound is reached.
    pub(crate) fn remember(&mut self, id: usize) {
        self.ids.push_back(id);
        while self.ids.len() > MAX_FINISHED_FIBERS {
            self.ids.pop_front();
        }
    }

    /// Consumes the tombstone for `id`; true when it was remembered.
    pub(crate) fn take(&mut self, id: usize) -> bool {
        if let Some(position) = self.ids.iter().position(|known| *known == id) {
            self.ids.remove(position);
            true
        } else {
            false
        }
    }
}

/// Builds the value a program holds for fiber `id` in the VM identified by
/// `vm_token`.
pub(crate) fn make_handle(id: usize, vm_token: usize) -> Value {
    let mut fields = Fields::new();
    fields.insert(
        HANDLE_FIELD.to_string(),
        Value::object(
            format!("{HANDLE_MARKER_PREFIX}{vm_token}:{id}"),
            Fields::new(),
        ),
    );
    Value::record(fields)
}

/// The fiber id a handle value names for `vm_token`, or `None` for anything
/// else: an ordinary record, a forged record, or a handle from another VM.
pub(crate) fn handle_id(value: &Value, vm_token: usize) -> Option<usize> {
    let ValueKind::Record(fields) = value.kind() else {
        return None;
    };
    if fields.len() != 1 {
        return None;
    }
    let ValueKind::Object(marker) = fields.get(HANDLE_FIELD)?.kind() else {
        return None;
    };
    let rest = marker.name.strip_prefix(HANDLE_MARKER_PREFIX)?;
    let (token_text, id_text) = rest.split_once(':')?;
    let token: usize = token_text.parse().ok()?;
    if token != vm_token {
        return None;
    }
    let id: usize = id_text.parse().ok()?;
    if marker.name != format!("{HANDLE_MARKER_PREFIX}{vm_token}:{id}") {
        return None;
    }
    Some(id)
}

pub(crate) fn spawn_requires_function(got: Option<&Value>) -> String {
    match got {
        Some(value) => format!("fiber.spawn requires a function, got {value}"),
        None => "fiber.spawn requires a function, got no arguments".to_string(),
    }
}

pub(crate) fn yield_outside_fiber() -> String {
    "fiber.yield can only be called inside a fiber".to_string()
}

pub(crate) fn resume_requires_handle(got: Option<&Value>) -> String {
    match got {
        Some(value) => format!("fiber.resume requires a fiber handle, got {value}"),
        None => "fiber.resume requires a fiber handle, got no arguments".to_string(),
    }
}

pub(crate) fn finished() -> String {
    "fiber is finished and cannot be resumed".to_string()
}

pub(crate) fn too_many_fibers() -> String {
    format!(
        "fiber.spawn: at most {MAX_LIVE_FIBERS} live fibers may exist at once; \
         resume or finish one before spawning another"
    )
}

pub(crate) fn output_limit_message(limit: usize) -> String {
    format!(
        "Output past the limit of {limit} bytes: this program said more than the \
         interpreter will hold"
    )
}

pub(crate) fn wrong_arity(method: &str, expected: &str, got: usize) -> String {
    format!("fiber.{method} expects {expected}, got {got} arguments")
}

/// Puts a failure raised inside a fiber at the joiner's resume call, so the
/// two engines surface it at the same place.
pub(crate) fn with_span(error: Error, span: Span) -> Error {
    match error {
        Error::Lexer(message, _) => Error::Lexer(message, span),
        Error::Parser(message, _) => Error::Parser(message, span),
        Error::Analyzer(message, _) => Error::Analyzer(message, span),
        Error::Runtime(message, _) => Error::Runtime(message, span),
        Error::Limit(message, _) => Error::Limit(message, span),
        Error::Io(message) => Error::Io(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_forged_fiber_handle_records_are_refused() {
        let token = next_vm_token();

        let mut numeric = Fields::new();
        numeric.insert(HANDLE_FIELD.to_string(), Value::Number(0.0));
        assert_eq!(
            handle_id(&Value::record(numeric), token),
            None,
            "a record spelling the hidden field with a guessed number is not a handle"
        );

        let mut wrong_marker = Fields::new();
        wrong_marker.insert(
            HANDLE_FIELD.to_string(),
            Value::object("deque".to_string(), Fields::new()),
        );
        assert_eq!(
            handle_id(&Value::record(wrong_marker), token),
            None,
            "a record carrying an unrelated object under the hidden field is not a handle"
        );

        let mut incomplete = Fields::new();
        incomplete.insert(
            HANDLE_FIELD.to_string(),
            Value::object(format!("{HANDLE_MARKER_PREFIX}{token}"), Fields::new()),
        );
        assert_eq!(
            handle_id(&Value::record(incomplete), token),
            None,
            "a marker without its fiber id is not a handle"
        );
    }

    #[test]
    fn edge_fiber_handle_is_scoped_to_its_vm() {
        let first = next_vm_token();
        let second = next_vm_token();
        assert_ne!(first, second, "each VM gets its own handle namespace");
        let handle = make_handle(7, first);
        assert_eq!(handle_id(&handle, first), Some(7));
        assert_eq!(
            handle_id(&handle, second),
            None,
            "a handle from one VM must not resolve in another VM"
        );
        assert_eq!(
            handle.to_string(),
            "{__fiber_handle: <object>}",
            "printing a handle must not leak a process-wide counter"
        );
    }

    #[test]
    fn edge_mutating_a_marker_field_cannot_retarget_a_handle() {
        let token = next_vm_token();
        let handle = make_handle(7, token);
        let ValueKind::Record(fields) = handle.kind() else {
            panic!("a handle must be a record");
        };
        let mut marker = fields
            .get(HANDLE_FIELD)
            .expect("a handle has the hidden field")
            .clone();
        assert!(
            marker.set_field("id", Value::Number(9.0)),
            "source can write fields on the marker object"
        );
        let mut forged = Fields::new();
        forged.insert(HANDLE_FIELD.to_string(), marker);
        assert_eq!(
            handle_id(&Value::record(forged), token),
            Some(7),
            "a written field must not change the id baked into the marker name"
        );
    }
}
