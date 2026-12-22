//! Shared, immutable field-layout descriptors for records.
//!
//! Every record used to own an independent `IndexMap`, so two records built with
//! the same field names in the same order still had two unrelated layouts. This
//! module gives that layout a name: a [`ShapeId`] identifies one immutable
//! ordered list of field names and the offset each field occupies.
//!
//! Shapes are interned, so the same key sequence always answers the same id, and
//! a shape is grown one field at a time through its transition table. That is
//! the V8 hidden-class arrangement: adding `age` to a shape that already has
//! `name` is one transition lookup, and every record that makes the same
//! transition shares the resulting descriptor. A record whose storage was copied
//! still answers the shape of its own key order, so a stale offset is impossible:
//! an offset is only ever read from the shape that owns it.
//!
//! A shape stores only its own field name and a pointer to its parent shape, so
//! a chain of `n` field additions retains `O(n)` descriptors and key strings
//! rather than copying the whole prefix at every step. The registry is also
//! capped at [`MAX_SHAPES`]: once full, new layouts answer
//! [`ShapeId::OVERFLOW`] instead of growing process-lifetime memory without
//! bound. The inline cache treats the overflow marker as an opaque shape key and
//! still verifies the cached field name at the remembered index, so correctness
//! never depends on a layout being tracked.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// The maximum number of distinct layouts the process-wide registry retains.
///
/// A program can grow a record key by key, creating one prefix layout per key;
/// without a cap those descriptors would live for the whole process. Past this
/// cap new layouts answer [`ShapeId::OVERFLOW`], which is a safe cache key even
/// though it cannot answer offsets.
pub const MAX_SHAPES: usize = 16_384;

/// The identifier of one interned record shape.
///
/// `ShapeId::EMPTY` is always the shape of a record with no fields, so a fresh
/// record needs no registry lookup to name its layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShapeId(pub u32);

impl ShapeId {
    /// The shape of a record with no fields.
    pub const EMPTY: ShapeId = ShapeId(0);

    /// The marker returned when the registry has reached [`MAX_SHAPES`].
    ///
    /// It names a layout the registry deliberately does not retain. Offset
    /// lookups answer `None`/empty, and the inline cache treats it as an opaque
    /// key whose remembered field is still checked by name before a hit is
    /// trusted.
    pub const OVERFLOW: ShapeId = ShapeId(u32::MAX - 1);

    /// The identifier as a plain integer, for caches that key on a `usize`.
    pub fn get(self) -> u32 {
        self.0
    }
}

/// One immutable field layout.
#[derive(Debug)]
struct Shape {
    /// The field this shape adds to its parent, or `None` for the empty shape.
    key: Option<String>,
    /// The shape this one extends.
    parent: ShapeId,
    /// How many fields the full chain contains.
    depth: usize,
    /// `(added field, resulting shape)` for every field this shape can grow by.
    transitions: HashMap<String, ShapeId>,
}

/// The interned shapes and the transition tables that link them.
#[derive(Debug)]
struct Registry {
    shapes: Vec<Shape>,
}

impl Registry {
    fn new() -> Self {
        Registry {
            shapes: vec![Shape {
                key: None,
                parent: ShapeId::EMPTY,
                depth: 0,
                transitions: HashMap::new(),
            }],
        }
    }

    /// Whether `key` already names a field in `shape`'s chain.
    fn contains_key(&self, shape: ShapeId, key: &str) -> bool {
        let mut current = shape;
        while current != ShapeId::EMPTY && current != ShapeId::OVERFLOW {
            let Some(entry) = self.shapes.get(current.0 as usize) else {
                return false;
            };
            match &entry.key {
                Some(existing) if existing == key => return true,
                Some(_) => current = entry.parent,
                None => return false,
            }
        }
        false
    }

    /// The shape reached by adding `key` to `from`, creating and interning it on
    /// first use.
    ///
    /// Adding a key the shape already has is the identity transition: a field
    /// overwrite never changes the layout, so a duplicate cannot append a second
    /// offset for the same name.
    fn transition(&mut self, from: ShapeId, key: &str) -> ShapeId {
        if from == ShapeId::OVERFLOW {
            return ShapeId::OVERFLOW;
        }
        let index = from.0 as usize;
        // A shape id always names a shape in this registry, and the registry is
        // only grown, so the index is in bounds. `get` rather than indexing keeps
        // a corrupted id from panicking: it falls back to the empty shape, which
        // is a wrong layout but never a crash.
        let Some(parent) = self.shapes.get(index) else {
            return ShapeId::EMPTY;
        };
        if let Some(&next) = parent.transitions.get(key) {
            return next;
        }
        let depth = parent.depth + 1;
        if self.contains_key(from, key) {
            return from;
        }
        if self.shapes.len() >= MAX_SHAPES {
            return ShapeId::OVERFLOW;
        }

        let id = ShapeId(self.shapes.len() as u32);
        self.shapes.push(Shape {
            key: Some(key.to_string()),
            parent: from,
            depth,
            transitions: HashMap::new(),
        });
        // Re-borrow the parent now that the push is done.
        if let Some(parent) = self.shapes.get_mut(index) {
            parent.transitions.insert(key.to_string(), id);
        }
        id
    }

    /// Like [`Registry::transition`], but the caller already proved `key` is
    /// not in `from` (a field map checked its own keys before inserting).
    fn transition_new(&mut self, from: ShapeId, key: &str) -> ShapeId {
        if from == ShapeId::OVERFLOW {
            return ShapeId::OVERFLOW;
        }
        let index = from.0 as usize;
        let Some(parent) = self.shapes.get(index) else {
            return ShapeId::EMPTY;
        };
        if let Some(&next) = parent.transitions.get(key) {
            return next;
        }
        let depth = parent.depth + 1;
        if self.shapes.len() >= MAX_SHAPES {
            return ShapeId::OVERFLOW;
        }

        let id = ShapeId(self.shapes.len() as u32);
        self.shapes.push(Shape {
            key: Some(key.to_string()),
            parent: from,
            depth,
            transitions: HashMap::new(),
        });
        if let Some(parent) = self.shapes.get_mut(index) {
            parent.transitions.insert(key.to_string(), id);
        }
        id
    }

    fn field_offset(&self, shape: ShapeId, key: &str) -> Option<usize> {
        if shape == ShapeId::EMPTY || shape == ShapeId::OVERFLOW {
            return None;
        }
        let target = self.shapes.get(shape.0 as usize)?;
        let mut current = shape;
        let mut distance = 0usize;
        loop {
            let entry = self.shapes.get(current.0 as usize)?;
            let existing = entry.key.as_deref()?;
            if existing == key {
                return Some(target.depth - 1 - distance);
            }
            distance += 1;
            current = entry.parent;
        }
    }

    fn keys(&self, shape: ShapeId) -> Vec<String> {
        if shape == ShapeId::EMPTY || shape == ShapeId::OVERFLOW {
            return Vec::new();
        }
        let Some(target) = self.shapes.get(shape.0 as usize) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(target.depth);
        let mut current = shape;
        while let Some(entry) = self.shapes.get(current.0 as usize) {
            let Some(key) = &entry.key else {
                break;
            };
            out.push(key.clone());
            current = entry.parent;
        }
        out.reverse();
        out
    }
}

/// The process-wide shape registry.
fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::new()))
}

/// Runs `body` with the registry locked.
///
/// A panic while the lock is held leaves the registry consistent because every
/// mutation is a push or an insert; recovering the guard keeps a test that
/// panicked from poisoning every later shape lookup.
fn with_registry<T>(body: impl FnOnce(&mut Registry) -> T) -> T {
    let mut guard = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    body(&mut guard)
}

/// The shape for `keys` in order, interning it if it is new.
///
/// This walks the transition table from [`ShapeId::EMPTY`] one key at a time, so
/// interning `["name", "age"]` also interns the intermediate `["name"]` shape a
/// record passes through when it grows field by field.
pub fn intern(keys: &[String]) -> ShapeId {
    intern_iter(keys.iter().map(String::as_str))
}

/// The shape for a borrowed key sequence, without cloning every key into a
/// temporary `Vec` first.
pub(crate) fn intern_iter<'a>(keys: impl IntoIterator<Item = &'a str>) -> ShapeId {
    with_registry(|registry| {
        let mut id = ShapeId::EMPTY;
        for key in keys {
            id = registry.transition(id, key);
        }
        id
    })
}

/// The shape for an iterator of keys already known to be unique.
///
/// A field map iterates its own unique keys starting from [`ShapeId::EMPTY`],
/// so no key can already appear in the chain being built. Skipping the parent
/// scan on that hot path avoids an `O(n²)` walk when a map with an unknown
/// cached shape is first interned.
pub(crate) fn intern_unique_iter<'a>(keys: impl IntoIterator<Item = &'a str>) -> ShapeId {
    with_registry(|registry| {
        let mut id = ShapeId::EMPTY;
        for key in keys {
            id = registry.transition_new(id, key);
        }
        id
    })
}

/// The shape reached by adding `key` to `from`.
///
/// Adding a field a shape already has is the same shape: overwriting a value
/// never changes a layout, so a duplicate key cannot leave a stale offset.
pub fn transition(from: ShapeId, key: &str) -> ShapeId {
    with_registry(|registry| registry.transition(from, key))
}

/// The shape reached by adding a key the caller has already checked is new.
pub(crate) fn transition_new(from: ShapeId, key: &str) -> ShapeId {
    with_registry(|registry| registry.transition_new(from, key))
}

/// The slot `key` occupies in `shape`, or `None` when the shape has no such
/// field.
pub fn field_offset(shape: ShapeId, key: &str) -> Option<usize> {
    with_registry(|registry| registry.field_offset(shape, key))
}

/// Every field name in `shape`, in insertion order.
pub fn keys(shape: ShapeId) -> Vec<String> {
    with_registry(|registry| registry.keys(shape))
}

/// How many fields `shape` describes.
pub fn len(shape: ShapeId) -> usize {
    if shape == ShapeId::OVERFLOW {
        return 0;
    }
    with_registry(|registry| {
        registry
            .shapes
            .get(shape.0 as usize)
            .map_or(0, |shape| shape.depth)
    })
}

/// A snapshot of the process-wide registry's retained resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistryStats {
    /// How many shapes the registry currently holds, including the empty shape.
    pub shapes: usize,
    /// Total bytes of field names retained in shape entries and transition
    /// tables.
    pub key_bytes: usize,
}

/// Measures the process-wide registry's retained shapes and key bytes.
pub fn registry_stats() -> RegistryStats {
    with_registry(|registry| {
        let mut key_bytes = 0usize;
        for shape in &registry.shapes {
            if let Some(key) = &shape.key {
                key_bytes += key.len();
            }
            for transition_key in shape.transitions.keys() {
                key_bytes += transition_key.len();
            }
        }
        RegistryStats {
            shapes: registry.shapes.len(),
            key_bytes,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    /// Interns `parts` in a fresh private registry so these unit tests never
    /// depend on how many layouts other tests in the process have consumed.
    fn intern_in(registry: &mut Registry, parts: &[&str]) -> ShapeId {
        let mut id = ShapeId::EMPTY;
        for part in parts {
            id = registry.transition(id, part);
        }
        id
    }

    #[test]
    fn test_same_key_sequence_interns_one_shape() {
        let mut registry = Registry::new();
        let first = intern_in(&mut registry, &["name", "age"]);
        let second = intern_in(&mut registry, &["name", "age"]);
        assert_eq!(first, second);
        assert_eq!(registry.field_offset(first, "name"), Some(0));
        assert_eq!(registry.field_offset(first, "age"), Some(1));
    }

    #[test]
    fn edge_a_different_key_order_is_a_different_shape() {
        let mut registry = Registry::new();
        let forward = intern_in(&mut registry, &["name", "age"]);
        let backward = intern_in(&mut registry, &["age", "name"]);
        assert_ne!(forward, backward);
        assert_eq!(registry.field_offset(backward, "age"), Some(0));
        assert_eq!(registry.field_offset(backward, "name"), Some(1));
    }

    #[test]
    fn edge_missing_field_has_no_offset() {
        let mut registry = Registry::new();
        let shape = intern_in(&mut registry, &["name"]);
        assert_eq!(registry.field_offset(shape, "age"), None);
        assert_eq!(registry.field_offset(shape, ""), None);
    }

    #[test]
    fn edge_transition_with_existing_key_is_identity() {
        let mut registry = Registry::new();
        let shape = intern_in(&mut registry, &["name"]);
        assert_eq!(registry.transition(shape, "name"), shape);
        assert_eq!(
            registry
                .shapes
                .get(shape.0 as usize)
                .map_or(0, |entry| entry.depth),
            1
        );
        assert_eq!(registry.keys(shape), names(&["name"]));
    }

    #[test]
    fn edge_unknown_shape_id_falls_back_without_panicking() {
        let mut registry = Registry::new();
        let unknown = ShapeId(999_999);
        assert_eq!(registry.field_offset(unknown, "name"), None);
        assert_eq!(registry.keys(unknown), Vec::<String>::new());
        assert_eq!(
            registry
                .shapes
                .get(unknown.0 as usize)
                .map_or(0, |entry| entry.depth),
            0
        );
        assert_eq!(registry.transition(unknown, "name"), ShapeId::EMPTY);
    }
}
