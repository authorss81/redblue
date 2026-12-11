# Redblue's memory model

Every value in a running program is one of nine shapes, and everything about
memory follows from how those shapes are stored.

```rust
// src/value.rs:248-257
pub enum Value {
    Nothing,
    Number(f64),
    Text(String),
    YesNo(bool),
    List(Shared<Vec<Value>>),      // Shared<T> = intrusive header + payload
    Record(Shared<Fields>),
    Object(String, Shared<Fields>),
    Function(FunctionValue),
    Builtin(&'static str),
}
```

## Reference counting is the collector; unreachable cycles get a trial-deletion pass

`src/value.rs:583` defines the whole ownership strategy with an intrusive header
stored immediately before each payload:

```rust
pub use crate::intrusive::Shared;
```

A `Shared` allocation is freed when its **last reference** goes away. The header
carries the reference count, so uniqueness is one atomic load beside the data
rather than a second pointer hop to an out-of-line control block. There is no tracing
collector, no mark-and-sweep pass, and nothing that runs in the background
looking for values nothing points at. A cycle has no last reference, so the end
of a run also performs one bounded trial-deletion pass over candidate values
(the next section). That pass is deterministic and runs on the program's own
thread; it is not a tracing GC.

Apart from that cycle pass, memory is reclaimed **predictably**, at the moment a
value becomes unreachable, without waiting for a collection cycle. There is no
pause, and no background thread walking the heap.

## Reading a variable copies the value

This is the part most likely to surprise you, so it is worth being precise about.

```rust
// src/value.rs:107, on FunctionValue::body
/// Behind an `Arc` because reading any variable clones the value bound to
/// it, and a recursive call reads the name it was reached through.
```

**Assignment copies; it does not alias.** `set a to b` does not make `a` and `b`
the same list. Mutating one cannot change the other. There is no reference type
in the language, so there is no way to accidentally build an alias.

The cost is copying, not zero-cost. For a long list that means real work, and
`Value::List` wrapping its contents in an `Arc` means the *outer* container is
shared cheaply while anything still costs a clone to read.

**What this buys:** a language where nothing can be accidentally aliased, and no
borrow checker to learn. **What it costs:** copying rather than passing by
handle. For a language whose first goal is readable English, that is a
deliberate trade, not an oversight.

## A reference cycle is broken by a deterministic trial-deletion collector

An `Arc` frees only when the **last** reference drops, so two values that
reference each other would keep each other alive forever:

```
list a contains list b
list b contains list a
      ↓
neither ever reaches zero references without help
      ↓
neither is ever freed by reference counting alone
```

Redblue does not use a tracing collector, and it does not leave that cycle to
leak. `redblue::collect_cycles()` performs a bounded **trial deletion** over the
values that can take part in a cycle — lists, records, objects and closure
captures. It snapshots the per-thread registries of cycle-capable nodes,
subtracts the references that come from inside the snapshot, and treats any node
with an outside reference as a root. Nodes reachable from a root stay, and the
rest have their outgoing edges cleared so their counts finally reach zero. A
registry outlives the thread that built it while any node it remembered is still
alive, so a cycle moved to another thread is still collected after its creator
exits.

The result is deterministic and runs synchronously on the calling thread. It
takes each function cache lock only long enough to snapshot that cache's entries,
so a program thread calling a memoised function is not stopped for the rest of
the walk. It is a work-list walk, never recursion, so a chain tens
of thousands of records deep is collected without overflowing the native stack.
Both interpreters run it at the end of a run when a cycle candidate was
recorded, while the program's globals and result are still roots. A candidate
is recorded when any thread releases a cycle-capable value from a global, local
scope or frame slot, writes a list, record, object or closure, or fills an
`lru_cache`; the flag is process-wide, so the run that collects need not be the
one that recorded it. A write arms the pass because it can close a cycle on the
node it publishes, and that cycle can then be torn down without any release
note. A host can also call `redblue::collect_cycles()` directly after dropping
the last handle.

The cost of a pass is **O(live)**: it snapshots every record, object, list and
closure the process still holds, whether or not it ever acquired a back-edge,
and allocates its index and work sets for that whole set. An explicit
`redblue::collect_cycles()` call always pays that cost. The automatic end-of-run
pass is gated: it runs only when some thread released a cycle-capable value, a
local scope or frame slot dropped one, wrote a cycle-capable node, or filled an
`lru_cache` — the operations that can orphan or close a cycle without the
program naming it. A program that only holds a large acyclic graph, without
releasing or writing any cycle-capable binding, therefore does not scan it on
every run; reassigning, dropping or writing even one list or record does arm one
pass. Nothing is scanned mid-run and nothing runs in the background.

Separately, releasing an *unshared* container marks the same candidate in
**O(1)**. It may be the only handle into a cycle it owns: plain `Drop` would
free the acyclic prefix without ever observing the still-shared descendant, so
the end-of-run pass must not be skipped. The mark is conservative — an unshared
acyclic container marks a pass that then finds nothing to collect — but it is a
single atomic store, so releasing a large structure costs no more than the
reference-count decrement. The flag is consumed once per run, so at most one
O(live) pass is paid, never a per-release subtree scan.

A cycle that is still reachable from a live binding is not collected: only a
graph with no outside reference is garbage.

## Numbers are `f64`, and integers stop being exact at 2^53

```rust
// src/value.rs:250
Number(f64),
// src/value.rs:109
/// `2^53`, the largest magnitude at which every whole number is still held
/// exactly.
```

Every number — including one written as an integer literal — is an IEEE-754
double. Values below `2^53` are exact. `9007199254740993` is not `9007199254740992`.

This matters more than it looks:

- **Money cannot be represented exactly.** Adding `0.1` ten times does not give
  `1.0`. This is the single most common way Redblue surprises someone.
- Loop counters are fine at any realistic size.
- Division can produce values with no exact representation, as can `sqrt` and
  `log`.

## Deep recursion is bounded, and the bound is catchable

Redblue does not overflow the native stack, because it does not use it the way a
naive interpreter does. Recursion is counted against a limit:

```
MAX_CALL_DEPTH = 1000        (build.rs:19)
MAX_ITERATIONS = 1_000_000   (interpreter.rs)
MAX_STEPS      = 32_000_000  (interpreter.rs)
```

The call-depth limit and the per-frame stack budget are deliberately the same
number, declared once in `build.rs` and shared between the interpreter and the
WebAssembly linker — otherwise the two would drift and one of them would be
wrong.

Exceeding the limit raises a **catchable** `Error::Limit`:

```redblue
try
    set deep to recurse(99999)
catch error
    say "caught: " + error
end
```

So runaway recursion is a recoverable error in a Redblue program, not a crash
that takes the process down. `src/bytecode/vm.rs:18-21` states it as a property
worth having: there is no path from a `.rbc` to a native stack overflow.

Each limit is overridable by environment variable when you need different
bounds:

| Limit | Variable |
|---|---|
| Call depth | `REDBLUE_MAX_CALL_DEPTH` |
| Loop iterations | `REDBLUE_MAX_ITERATIONS` |
| Total steps | `REDBLUE_MAX_STEPS` |

## Summary

| Question | Answer |
|---|---|
| Is there a garbage collector? | No tracing GC. `Arc` frees on last reference. |
| Is there cycle collection? | Yes. A deterministic trial-deletion pass breaks unreachable cycles. |
| Does assignment alias? | No. Reading a variable **copies**. |
| Are there references or pointers? | No. Nothing can alias. |
| Are integers exact? | Up to `2^53`. Past that, floating point. |
| Can I run out of stack? | No. Bounded by `MAX_CALL_DEPTH`, catchable. |

## See also

- `SPEC.md` — the language specification
- `docs/GRAMMAR.md` — grammar reference
- `src/value.rs` — where every claim above is defined