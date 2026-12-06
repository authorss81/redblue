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
| **149** | *Value Layout Compression* (partial) | `rb-bench` allocation-heavy suite (`fib`, `primes`, `concat`, `lex`) | 15.901 ms (sum of medians) | 13.850 ms (sum of medians) | **$1.15\times$ ratio of summed medians** (per-workload median $1.09\times$) | **+12.9% summed; +8.3% median; `lex` −2.8% (regressed)** | 3,748 tests identical; `cmp` pre/post `rb compile examples/fizzbuzz.rb` $\rightarrow$ **identical** |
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
| **149** | `size_of::<Value>()` | 112 B | 16 B | $7.0\times$ (85.7% smaller) | Stack slot / inline enum word only. Heap payloads are allocated separately and are reported in §3. |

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
  `Value` is a one-word handle over the boxed variant: `pub struct Value(Box<ValueKind>)`.
  The variants keep their payloads (the payloads wider than one word are boxed),
  but the top-level discriminant moves into the box, so the stack word is a
  single pointer. On 64-bit targets that is **8 bytes**, down from 112, and it
  satisfies the authoritative acceptance without unsafe tag arithmetic. Bytecode
  and observable answers are unchanged; the tag is the boxed enum's
  discriminant, so float/int/bool/nil/heap-tag roundtrips stay lossless. See
  `phases/phase-149/ACCEPTANCE_STATUS.md`.
* **Hardware**: GitHub Actions `ubuntu-latest` runner — AMD EPYC 7763 (4 vCPU),
  Ubuntu 26.04.1 LTS, x86_64, `rustc 1.100.1`, release build
  (`cargo build --release --bin rb-bench`). This is the same runner profile the
  benchmark harness uses; the CPU model is reported by `/proc/cpuinfo` on that
  runner.
* **Measured Sizes (exact stack word)**:
  ```bash
  cargo test --test phase_149_value_size_test edge_value_is_one_machine_word
  # before: size_of::<Value>() = 112
  # after:  size_of::<Value>() = 8   (equality, the phase acceptance)
  ```

* **Wall-clock (back-to-back, alternating pre/post, median of five runs)**:
  Both binaries were built from the same machine and run in the same session; the
  pre-change tree was checked out at `d6cfa8c` and built beside this tree.

  | Workload | Before | After | Speedup |
  | :--- | ---: | ---: | ---: |
  | `fibonacci(20)` | 0.485 ms | 0.437 ms | $1.11\times$ |
  | `primes(1000)` | 14.606 ms | 12.628 ms | $1.16\times$ |
  | `concat(200)` | 0.541 ms | 0.507 ms | $1.07\times$ |
  | `lex(200)` | 0.269 ms | 0.278 ms | $0.97\times$ (**regressed**) |
  | **Sum of medians** | **15.901 ms** | **13.850 ms** | **$1.15\times$** |

  The $1.15\times$ figure is the ratio of the **summed** per-workload medians,
  not an aggregate median. The median of the four per-workload speedups is
  $1.09\times$, and `lex(200)` actually regressed by about 3%; that regression is
  stated here rather than averaged away.

* **Timing caveat**: the wall-clock table above was measured during the
  payload-boxing step, before the final one-word handle landed. It records the
  payload-boxing improvement; the final 8-byte handle adds one indirection for
  inline kinds, so those numbers are not presented as the final layout's
  timings.
* **Actual allocation per value** (counting `GlobalAlloc`, requested bytes):
  the handle word is 8 B on the stack; the boxed `ValueKind` adds its heap
  allocation; a text `"hello"` adds a 24 B
  `Box<String>` plus its 5 B buffer (29 B heap, 45 B total); a builtin `"say"`
  adds 27 B; a date adds 12 B; a decimal adds 104 B; a 100-number list adds
  1,640 B (16 B per element); a two-field record adds 318 B; a one-field object
  adds 353 B. The 85.7% figure is the stack word only, which is why it is kept in
  §2b and not in the speedup columns.
* **Bytecode Fixed Point** (same machine, same source):
  ```bash
  /tmp/rb149-base/target/release/rb compile examples/fizzbuzz.rb -o base.rbc
  target/release/rb         compile examples/fizzbuzz.rb -o cur.rbc
  cmp base.rbc cur.rbc && echo identical
  # identical (both files 1076 bytes)
  ```
* **Semantic Invariant**: `cargo test` — 3,748 passed, 0 failed, 102 binaries
  plus doc tests; the layout change emits no codegen difference, and the fixed
  point above proves the compiled bytes match rather than asserting it "by
  construction".
