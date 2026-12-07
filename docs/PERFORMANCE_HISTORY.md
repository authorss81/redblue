# Redblue Performance History & Cumulative Speedup Registry

<!-- Maintained per Section 17 of docs/FUTURE_ROADMAP_AND_DEFERRED.md and BENCH.md -->

## 1. Architectural Purpose & The "Single File" Invariant

In high-performance language runtimes (such as V8, LuaJIT, PyPy, and Julia), performance optimizations are never evaluated in isolation. Every speedup phase must measure its concrete speedup against the **exact previous baseline on the same hardware**, proving:
1. **Measurable Speedup**: Quantitative wall-time or instruction-count improvement ($\Delta\%$, speedup multiplier).
2. **Bytecode / Semantic Invariance**: Proof that the faster compiler/runtime emits byte-identical bytecode or produces identical mathematical answers (`cmp == identical`, 100% test pass).
3. **Historical Regression Prevention**: A unified cumulative log preventing performance regressions from slipping in unnoticed during later refactors.

### The Single-File Rule
**Every speedup phase in Redblue must append its before/after benchmark numbers, hardware profile, and speedup multiplier to this file before its landing gate passes.**

---

## 2. Cumulative Speedup Ladder

| Phase | Optimization Name | Target Workload | Before (Baseline) | After (Optimized) | Speedup Multiplier | Delta (%) | Semantic Invariant Verified |
| :---: | :--- | :--- | :---: | :---: | :---: | :---: | :---: |
| **073** | *Continuous Benchmark Harness* | Standard suite (`fib`, `primes`, `concat`, `lex`) | Baseline set | Baseline set | $1.00\times$ | *Baseline Established* | 2,708 tests green, zero regression |
| **074** | *Chained Hash Interning Table* | Self-hosted compilation of `bootstrap/compiler.rb` | 147.34s | 70.07s | **$2.10\times$** | **+52.4% faster** | `cmp timed-old-out.rbc timed-new-out.rbc` $\rightarrow$ **identical** |
| **149** | *Value Layout Compression* | `rb-bench` allocation-heavy suite (`fib`, `primes`, `concat`, `lex`) | 12.643 ms (sum of medians) | 11.715 ms (sum of medians) | **$1.08\times$ ratio of summed medians** (per-workload median $1.05\times$) | **+7.9% summed; +4.8% median; `concat` −3.6% (regressed)** | Full suite green; `cmp` pre/post `rb compile examples/fizzbuzz.rb` $\rightarrow$ **identical** |
| **173** | *Inline Caching & Hidden Classes* | Property access on objects & records (`p.x + p.y`) | *Pending S17* | *Pending S17* | Target: $\ge 4.0\times$ | Target: $+75.0\%$ | Shape transition tree identical |
| **174** | *Monomorphic Unboxing* | Tight numeric loops & arithmetic (`sum`, `fib`, `primes`) | *Pending S17* | *Pending S17* | Target: $\ge 5.0\times$ | Target: $+80.0\%$ | Exact IEEE-754 / integer parity |
| **175** | *Escape Analysis & SRA* | Temporary record allocations & point math | *Pending S17* | *Pending S17* | Target: $\ge 3.0\times$ | Target: $+66.7\%$ | Zero heap allocation in loop |
| **176** | *SIMD Vectorization (AVX2/NEON)*| Matrix dot products, vector addition, array filters | *Pending S17* | *Pending S17* | Target: $\ge 8.0\times$ | Target: $+87.5\%$ | Exact 64-bit float precision |
| **177** | *Direct Threaded Dispatch VM* | Bytecode interpreter dispatch loop overhead | *Pending S17* | *Pending S17* | Target: $\ge 2.2\times$ | Target: $+55.0\%$ | Instruction trace equivalence |
| **178** | *Cranelift Native JIT Machine Codegen*| Full native execution of hot loops & functions | *Pending S17* | *Pending S17* | Target: $\ge 15.0\times$ | Target: $+93.3\%$ | Fixed-point bootstrap identical |

### 2b. Representation Size Ladder (memory, not wall-clock)

Size measurements live in their own table so they are never presented as a
speedup multiplier.

| Phase | Type | Before | After | Reduction | Scope |
| :---: | :--- | ---: | ---: | ---: | :--- |
| **149** | `size_of::<Value>()` | 112 B | 8 B | $14.0\times$ (92.9% smaller) | Stack slot / one-word handle only. Heap payloads are allocated separately and are reported in §3. |

---

## 3. Detailed Phase Benchmarking Reports

### Phase 074: Chained Hash Interning Table
* **Landed Commit**: [`e54a690`](https://github.com/authorss81/redblue/commit/e54a690)
* **Optimization Mechanism**:
  Replaced the linear $O(N)$ `G_INTERN` scan in `to intern(raw)` with a 256-bucket chained hash table. Uses a deterministic byte hash reduced so every intermediate is exact in `f64`.
* **Hardware**: Ubuntu 24.04 LTS (Azure Hosted Compute, 4 vCPUs)
* **Measured Timings (Back-to-Back Control on Same Machine)**:
  ```bash
  $ target/debug/rb run target/tmp/compiler-old-timed.rb bootstrap/compiler.rb target/tmp/timed-old-out.rbc
  codegen_seconds 147.343627442

  $ target/debug/rb run target/tmp/compiler-new-timed.rb bootstrap/compiler.rb target/tmp/timed-new-out.rbc
  codegen_seconds 70.074412387

  $ cmp target/tmp/timed-old-out.rbc target/tmp/timed-new-out.rbc && echo identical
  identical
  ```
* **Performance Gain**:
  $$\text{Speedup} = \frac{147.34\text{s}}{70.07\text{s}} = 2.1026\times \quad (+52.44\%\text{ reduction in compile time})$$
* **Invariant**: Byte-identical bytecode output across both stages.

---

### Phase 073: Continuous Benchmark Suite
* **Landed Commit**: [`71ce4f8`](https://github.com/authorss81/redblue/commit/71ce4f8)
* **Optimization Mechanism**:
  Established the automated continuous regression testing framework (`tests/bench/mod.rs`, `tests/bench_test.rs`, and CLI `--compare`).
* **Hardware**: Intel(R) Xeon(R) 6973P-C (4 CPUs)
* **Baseline Measurements**:
  * `fibonacci(20)`: 0.971 ms
  * `primes(1000)`: 41.473 ms
  * `concat(200)`: 0.936 ms
  * `lex(200)`: 0.613 ms

---

## 4. Requirements for Future Speedup Phases (Phases 176–183)

When executing any optimization phase, the agent must adhere to the following protocol:
1. **Back-to-Back Comparison**: Run both the unmodified base compiler and the optimized compiler on the **exact same machine** within the same workflow run to eliminate cloud runner hardware variance.
2. **Bytecode Fixed-Point Check**: Assert that compiler optimizations emit byte-identical bytecode:
   ```bash
   cmp stage1_unoptimized.rbc stage2_optimized.rbc
   ```
3. **Append Entry to This File**: Update the table in Section 2 and append the reproduction snippet to Section 3 of `docs/PERFORMANCE_HISTORY.md`.

### Phase 149: Value Layout Compression (8-byte one-word handle)
* **Optimization Mechanism**:
  `Value` is a one-word handle over a shared variant:
  `pub struct Value(Arc<ValueKind>)`. The variants keep their payloads, but the
  top-level discriminant moves behind the handle, so the stack word is a single
  pointer. On 64-bit targets that is **8 bytes**, down from 112, and it satisfies
  the authoritative acceptance without unsafe tag arithmetic. This is **not**
  IEEE-754 NaN boxing: primitives are not inlined, so the "eliminates pointer
  dereferences for primitives" goal remains deferred as Phase 149b. The handle is
  an `Arc` rather than a `Box` so reading a binding clones the handle with a
  refcount increment and no payload copy; the writers (`Value::append`,
  `Value::set_field`) clone through `Arc::make_mut` first, so copy-on-write
  semantics are unchanged.
  Bytecode and observable answers are unchanged; the tag is the shared enum's
  discriminant, so float/int/bool/nil/heap-tag roundtrips stay lossless. See
  `phases/phase-149/ACCEPTANCE_STATUS.md`.
* **Cost this phase accepts**: constructing a value, including a scalar, still
  allocates one `Arc` control block plus its `ValueKind`. Reading it is cheap,
  but the allocation is real and is why the table below reports regressions as
  well as gains instead of claiming the layout is free. `Rc` cannot replace the
  `Arc`: a `Vm` carrying `Value`s is moved to the sized interpreter thread, so
  `Value` must be `Send`. `tests/phase_149_allocation_test.rs` pins both the
  allocation-free read and the allocation that construction still performs.
* **Hardware**: GitHub Actions `ubuntu-latest` runner — AMD EPYC 9V74 (4 vCPU),
  Ubuntu 26.04.1 LTS, x86_64, `rustc 1.100.1`, release build
  (`cargo build --release --bin rb-bench --bin rb`). The CPU model is reported
  by `/proc/cpuinfo` on that runner.
* **Measured Sizes (exact stack word)**:
  ```bash
  cargo test --test phase_149_value_size_test edge_value_is_one_machine_word
  # before: size_of::<Value>() = 112
  # after:  size_of::<Value>() = 8   (equality, the phase acceptance)
  ```

* **Wall-clock (back-to-back, alternating pre/post, median of nine runs)**:
  The pre-change tree is checked out at `d6cfa8c` in `/tmp/rb149-base` and built
  beside this tree with the same `rustc`. Each row alternates the two release
  binaries, base then current, nine times and takes each side's median, so a slow
  run on either side cannot favour one layout. Raw milliseconds, in run order:

  | Workload | Base runs (ms) | Current runs (ms) | Median before | Median after | Speedup |
  | :--- | :--- | :--- | ---: | ---: | ---: |
  | `fibonacci(20)` | 0.421, 0.415, 0.424, 0.398, 0.386, 0.453, 0.372, 0.390, 0.372 | 0.396, 0.371, 0.368, 0.364, 0.375, 0.376, 0.381, 0.460, 0.371 | 0.398 ms | 0.375 ms | $1.06\times$ |
  | `primes(1000)` | 11.532, 11.790, 11.565, 11.575, 11.486, 11.622, 11.590, 11.476, 11.617 | 10.817, 10.680, 10.778, 10.778, 10.516, 10.662, 10.636, 10.566, 10.647 | 11.575 ms | 10.662 ms | $1.09\times$ |
  | `concat(200)` | 0.464, 0.419, 0.427, 0.411, 0.431, 0.412, 0.420, 0.434, 0.429 | 0.481, 0.450, 0.430, 0.454, 0.418, 0.451, 0.442, 0.443, 0.430 | 0.427 ms | 0.443 ms | $0.96\times$ (**regressed**) |
  | `lex(200)` | 0.243, 0.362, 0.310, 0.238, 0.257, 0.232, 0.259, 0.225, 0.223 | 0.236, 0.261, 0.270, 0.229, 0.235, 0.313, 0.231, 0.225, 0.221 | 0.243 ms | 0.235 ms | $1.03\times$ |
  | **Sum of medians** | | | **12.643 ms** | **11.715 ms** | **$1.08\times$** |

  The $1.08\times$ figure is the ratio of the **summed** per-workload medians,
  not an aggregate median. The median of the four per-workload speedups is
  $1.05\times$. `concat(200)` regressed by about 3.6% and is stated here rather
  than averaged away; the numeric loops that dominate runtime (`primes`) are
  faster because the 8-byte slot copy costs less than the 112-byte inline enum
  copy even with one allocation per constructed scalar.
* **Actual allocation per value**: the handle word is 8 B on the stack; the
  `Arc<ValueKind>` adds one shared allocation (a 16 B control block plus the
  `ValueKind` discriminant and payload). Text and builtin names now store their
  `String` directly in `ValueKind` (the outer `Arc` already provides the
  indirection), so those values no longer have a redundant inner `Box<String>`.
  Lists, records and objects keep their own shared payload allocations. Those
  heap bytes are not part of the checkable acceptance and are not presented as
  a speedup. The $14.0\times$ (92.9%) figure is the stack word only, which is why
  it is kept in §2b and not in the speedup columns.
* **Reproduction**:
  ```bash
  git worktree add --detach /tmp/rb149-base d6cfa8c
  cargo build --release --bin rb-bench --bin rb --manifest-path /tmp/rb149-base/Cargo.toml
  cargo build --release --bin rb-bench --bin rb
  # alternate the two rb-bench binaries nine times per workload and take medians:
  /tmp/rb149-base/target/release/rb-bench primes 1000
  target/release/rb-bench primes 1000
  ```
* **Bytecode Fixed Point** (same machine, same source):
  ```bash
  /tmp/rb149-base/target/release/rb compile examples/fizzbuzz.rb -o base.rbc
  target/release/rb         compile examples/fizzbuzz.rb -o cur.rbc
  cmp base.rbc cur.rbc && echo identical
  # identical (both files 1076 bytes)
  ```
* **Semantic Invariant**: the full suite is green, including the phase-149
  guard that `Value::number` still refuses a non-finite computed number; the
  layout change emits no codegen difference, and the fixed point above proves
  the compiled bytes match rather than asserting it "by construction".
