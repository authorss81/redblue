# Redblue Memory Architecture — Hybrid 4-Layer Design (`MEM-001`)

> **Status:** Top-Priority `[OPEN]` Architectural Blueprint (tracked in [`OUT_OF_SCOPE_FINDINGS_LEDGER.md`](OUT_OF_SCOPE_FINDINGS_LEDGER.md) as **`MEM-001`**)
> **Model:** **Nim ORC + Perceus/FBIP + Opt-in Ownership + Scoped Arenas**
> **Baseline:** Redblue `v0.59.1` (after `phase-219` shipped 8-byte inline NaN-boxed `Value(u64, PhantomData<Arc<CycleCell>>)`)

---

## 1. Why This Architecture?

Redblue has four simultaneous constraints that eliminate naive single-paradigm collectors:

1. **Plain-English zero-annotation ergonomics** — ordinary scripts and ported Python/JS/Ruby packages must never fight a Rust borrow checker.
2. **No stop-the-world (STW) pauses** — required for bare-metal `rbos` kernel code, 120 FPS `rbl-gui` rendering, and deterministic RAII cleanup of files/sockets.
3. **WASM & cross-platform portability** — must run cleanly on `wasm32-unknown-unknown`, Linux, macOS, Windows, and `rbos`.
4. **~1.0× Rust speed on hot paths** — eliminating atomic refcount churn and heap allocations on scalars, loops, and typed numeric collections.

### Paradigm Comparison

| Paradigm (Exemplars) | Throughput | Latency / Pauses | Cycle Leaks | Concurrency / `Send` | Plain-English UX | Fit for Redblue |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Perceus / FBIP + Reuse** (Lean 4, Koka) | High (`rc==1` in-place) | **Deterministic** | Needs weak/cycle fallback | Non-atomic local, atomic shared | **Excellent** | **Core pillar (Layer 2)** |
| **Nim ORC** (non-atomic ARC + trial deletion) | High (move + RC elision) | **Deterministic** (bounded sweeps) | **Solved** (trial deletion) | Thread-isolated heaps + move | **Excellent** | **Core pillar (Layers 2–3)** |
| **Lobster Compile-Time RC** | Very high (~95% RC elided) | Deterministic | Exit leak report only | Complex for dynamic graphs | Good | **Elision + leak verifier (Layers 1, 4)** |
| **Generational Tracing GC** (OCaml 5, Go, JVM) | **Very high** for churn | Periodic pauses | Solved automatically | Hard multicore GC | Excellent | Rejected (`rbos`/GUI pause risk) |
| **Borrow Checker** (Rust, Mojo) | **Maximum** (0 cost) | **Zero pauses** | Prevented by default | **Best** | Steep | Opt-in fast paths only (Layer 4) |
| **Vale Generational Refs** | High for linear | Deterministic | Single-owner default | Regions | Moderate | Partial inspiration (arenas/safety) |
| **Swift 6** (`~Copyable` + ARC + region isolation) | High on `~Copyable` | Mostly deterministic | Needs `weak`/cycle | **Strong** (`Sendable` regions) | Good | **Inspiration for send boundaries (Layer 2)** |

---

## 2. Current State (`Redblue v0.59.1`)

- **Already shipped (`phase-219`)**: `pub struct Value(u64, PhantomData<Arc<CycleCell>>)` in `src/value.rs:1215` — `Number`, `YesNo`, and `Nothing` are inline zero-allocation, zero-RC 8-byte quiet-NaN-boxed values (`TAG_NOTHING`, `TAG_YESNO`, `TAG_HEAP`, `TAG_HEAP_INDIRECT`, `CANONICAL_NAN_BITS`).
- **Remaining bottlenecks causing leaks, lock contention, and `93.1×` `list_sum_50k`**:
  1. No **CI/test-mode exit leak-verifier harness** (Lobster-style) to fail loudly on leaked cycles, detached-thread slots, or unbalanced `TAG_HEAP_INDIRECT` entries.
  2. Heap values (`Text`, `List`, `Record`, `Object`) still use **process-wide atomic `Arc<CycleCell>`** even when never shared across threads.
  3. Perceus **reuse tokens / FBIP** are not generalized past `Arc::make_mut` on `append`.
  4. `CYCLE_REGISTRIES: Mutex<Vec<Arc<RegistrySlot>>>` (`src/value.rs:3940`) is a **global mutex** holding detached-thread weak slots under contention until full trial-deletion sweeps (`CYCLE_COLLECTION_INTERVAL = 1024`).
  5. No **language-level `Weak` references**, no **static RC elision / borrow inference**, no **general scoped per-request/per-frame arenas**, and no **explicit unboxed typed collections (`List<Int>`, `List<Float>`, `ByteArray`)**.

---

## 3. The 4-Layer Architecture

```mermaid
flowchart TD
    L1["Layer 1 (phase-341): Inline Value(u64) Audit + Leak-Verifier Harness\n(builds on phase-219 NaN-boxing)"]
    L2["Layer 2 (phase-342): Thread-Local Non-Atomic Rc\n+ Send-Boundary Isolation (Nim ORC / Swift 6) + Perceus Reuse (FBIP)"]
    L3["Layer 3 (phase-343): Per-Thread Purple-Root Trial-Deletion Collector\n+ First-Class Weak + Deterministic Drop Verifier"]
    L4["Layer 4 (phase-344): Static RC Elision & Borrow Inference\n+ Scoped Arenas + Unboxed List<Int>/List<Float>/ByteArray"]
    L1 --> L2 --> L3 --> L4
```

### Layer 1 — Inline Value Representation (Zero-RC Scalars) + Leak-Verifier Harness
- **Status of NaN-boxing:** **Completed in `phase-219`** (`Value(u64)` with `TAG_NOTHING`, `TAG_YESNO`, `TAG_HEAP`, `TAG_HEAP_INDIRECT`).
- **Layer 1 deliverables (`phase-341`)**:
  - Audit every scalar path (`Number`, `YesNo`, `Nothing`, `CANONICAL_NAN_BITS`, `-0.0`, `±Inf`, 53-bit ints) and `TAG_HEAP_INDIRECT` slot lifecycle to guarantee zero scalar heap allocations and zero leaked side-table slots.
  - Ship a **CI/test-mode Lobster-style exit leak-verifier harness** (opt-in flag/env + unit-test helper) counting live `CycleCell` nodes, indirect side-table entries, and detached `RegistrySlot`s before and after execution — failing loudly with node-kind breakdown on any non-zero net leak.
  - Document hardware-verified baseline allocation counts in `docs/PERFORMANCE_HISTORY.md`.

### Layer 2 — Thread-Local Non-Atomic ARC + Send-Boundary Isolation + Perceus Reuse (FBIP)
- **Deliverables (`phase-342`)**:
  - Replace default process-wide atomic `Arc<CycleCell>` with **thread-local non-atomic `Rc` headers** for values owned by a single thread/interpreter/VM (eliminating atomic cache-line traffic on every clone/drop).
  - **Send-boundary isolation (Nim ORC / Swift 6 region-isolation style)**: Crossing a thread/channel/task boundary (`channel`, `parallel`, `spawn`) either **moves an isolated unique subgraph** (zero copy, re-homed cleanly to receiver thread) or **promotes to shared immutable/atomic `Arc`** when genuinely aliased. Never permit non-atomic `Rc` to race across threads (`Send` soundness enforced by type system + tests).
  - **Perceus Reuse Tokens (FBIP — Functional-But-In-Place)**: Generalize unique-owner (`rc == 1`) in-place mutation beyond `Value::append` to `List` transforms (`map`/`filter`/`push`/`set_index`), `Record` field updates, `Object` updates, and `Text` concatenation/builders — returning a freed cell as a reuse token whenever size matches.

### Layer 3 — Bounded Per-Thread Trial-Deletion Cycle Collector + First-Class `Weak` + Drop Verification
- **Deliverables (`phase-343`)**:
  - Eliminate the global `CYCLE_REGISTRIES: Mutex<Vec<Arc<RegistrySlot>>>` bottleneck: every thread owns a **private purple-root buffer and trial-deletion collector** with zero cross-thread mutex locking on normal execution. Only explicitly promoted cross-thread `Arc` graphs participate in atomic/shared collection.
  - Expose **language-level `Weak` references** (`weak(value)`, `upgrade(w)` returning `Option`/value or `nothing`, `is_alive(w)`) so caches, parent pointers, DOM/GUI trees, and observer lists break cycles cleanly by construction.
  - Integrate **deterministic scope cleanup** (`using` / LIFO `defer` verification) and wire the Layer 1 exit leak verifier into CI tests proving zero leaks across cyclic records, closures, objects, and cross-thread channel transfers.

### Layer 4 — Static RC Elision, Borrow Inference, Scoped Arenas & Unboxed Typed Collections
- **Deliverables (`phase-344`)**:
  - **Automatic static RC elision & borrow inference (Lobster / Swift style)**: Compiler pass infers borrowed parameters (read-only args do not bump RC on call/return), eliminates paired `inc`/`dec` ops inside loops, and sinks short-lived allocations. Target: eliminate **80–95%** of dynamic RC ops in hot loops.
  - **Scoped per-request / per-frame region arenas**: Exposed for runtime internals (`rbos` kernel, HTTP handlers, `rbl-gui` frame loops) and opt-in `.rbl` blocks (`with_arena` / `arena` scope) delivering $O(1)$ bump allocation and $O(1)$ bulk free with zero cycle tracking.
  - **Explicit unboxed typed collections (`List<Int>`, `List<Float>`, `ByteArray`)**: Contiguous packed storage with zero per-element `Value` headers or RC ops, unlocking `~1.0×` Rust speed on `list_sum_50k`, `n-body`, `spectral-norm`, `matmul`, and DSP workloads — without requiring borrow-checker annotations in ordinary plain-English `.rbl` code.

---

## 4. Pros & Cons vs Alternatives

- **Advantages**:
  - Zero stop-the-world GC pauses (`rbos`, `rbl-gui` 120 FPS, real-time audio/CLI).
  - Plain-English ergonomics unchanged — zero mandatory lifetime or borrow annotations.
  - Deterministic destruction of OS resources (files, sockets, locks, PTYs).
  - Eliminates global mutex contention and detached-thread slot leaks.
  - Direct path to `<= 1.05×` Rust parity on both compute (`tight_int_loop`, `fib_24`) and collection (`list_sum_50k`) benchmarks.
- **Trade-offs**:
  - Requires careful `Send`/isolation invariants at thread boundaries (enforced by Layer 2 negative tests).
  - Arbitrary mutable cyclic graphs still incur bounded per-thread trial-deletion work unless broken with `Weak` or allocated inside an arena.
  - Higher compiler complexity than a naive single-heap tracing GC — mitigated by the strict 4-phase staged rollout (`phase-341 → 342 → 343 → 344`).
