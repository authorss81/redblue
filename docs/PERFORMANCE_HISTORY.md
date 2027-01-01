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
| **074** | *Chained Hash Interning Table* | Self-hosted compilation of `bootstrap/compiler.rbl` | 147.34s | 70.07s | **$2.10\times$** | **+52.4% faster** | `cmp timed-old-out.rbc timed-new-out.rbc` $\rightarrow$ **identical** |
| **149** | *Value Layout Compression* | `rb-bench` allocation-heavy suite (`fib`, `primes`, `concat`, `lex`) | 12.643 ms (sum of medians) | 11.715 ms (sum of medians) | **$1.08\times$ ratio of summed medians** (per-workload median $1.05\times$) | **+7.9% summed; +4.8% median; `concat` −3.6% (regressed)** | Full suite green; `cmp` pre/post `rb compile examples/fizzbuzz.rb` $\rightarrow$ **identical** |
| **150** | *Bytecode Constant Folding & Literal-Branch Pruning* | 20,000 literal-arithmetic statements (compile) and a 300,000-iteration literal loop (run) | 49.024 ms compile / 391.565 ms run | 43.613 ms compile / 214.444 ms run | **$1.12\times$ compile; $1.83\times$ run** | compile **+11.0%**; run **+45.2%** | Loop output unchanged; stage 1 vs stage 2 `cmp` $\rightarrow$ **identical** |
| **151** | *Inline Caches for Record Property Sites* | 4,000,000 reads of a 200-field record through `rb vm` | 1.87 s | 1.66 s | **$1.13\times$** | **+11.2% faster** | Bytecode byte-identical; all record/property tests green |
| **153** | *O(1) Cycle-Release Marking* | 1,000 releases of a 25,001-node unshared nested list (`src/value.rs` unit bench) | 284.675 ms (284,675 ns/release) | 3.345 µs (3.3 ns/release) | **$\approx 85{,}000\times$ on the release path** | **−99.999%** | A released cycle-capable value still marks the end-of-run pass; all 31 phase-153 tests green (plus the engine unit tests); `rb compile` bytecode identical |
| **173** | *Inline Caching & Hidden Classes* | Property access on objects & records (`p.x + p.y`) | *Pending S17* | *Pending S17* | Target: $\ge 4.0\times$ | Target: $+75.0\%$ | Shape transition tree identical |
| **174** | *Monomorphic Unboxing* | Tight numeric loops & arithmetic (`sum`, `fib`, `primes`) | *Pending S17* | *Pending S17* | Target: $\ge 5.0\times$ | Target: $+80.0\%$ | Exact IEEE-754 / integer parity |
| **175** | *Escape Analysis & SRA* | Temporary record allocations & point math | *Pending S17* | *Pending S17* | Target: $\ge 3.0\times$ | Target: $+66.7\%$ | Zero heap allocation in loop |
| **176** | *SIMD Vectorization (AVX2/NEON)*| Matrix dot products, vector addition, array filters | *Pending S17* | *Pending S17* | Target: $\ge 8.0\times$ | Target: $+87.5\%$ | Exact 64-bit float precision |
| **177** | *Direct Threaded Dispatch VM* | Bytecode interpreter dispatch loop overhead | *Pending S17* | *Pending S17* | Target: $\ge 2.2\times$ | Target: $+55.0\%$ | Instruction trace equivalence |
| **178** | *Cranelift Native JIT Machine Codegen*| Full native execution of hot loops & functions | *Pending S17* | *Pending S17* | Target: $\ge 15.0\times$ | Target: $+93.3\%$ | Fixed-point bootstrap identical |
| **189** | *Contiguous In-Place Matrix Kernels (AVX2 + scalar fallback)* | Elementwise `matrix.add`/`scale` at 1M, 100k and 1k elements; tiny `matrix.matmul` | 1M: add 787.686 µs, scale 510.475 µs; 100k: add 49.923 µs, scale 20.163 µs | 1M: add 542.68 µs, scale 272.0 µs; 100k: add 17.282 µs, scale 13.783 µs | **$1.45\times$ add / $1.88\times$ scale (1M); $2.89\times$ / $1.46\times$ (100k); $2.85\times$ / $2.55\times$ (1k); dot $1.18\text{–}3.07\times$ at ≤4x4** | add **+31.1%**, scale **+46.7%** at 1M; large dot kept on `ndarray` (dense kernel was $0.236\times$) | Same scalar answers within `1e-12`; NaN/empty/overflow/malformed tests green; large matmul unchanged on matrixmultiply dgemm |
| **191** | *Hot-Loop Profiling Counters & Verified SSA/IR Lowering Skeleton* | 300,000-iteration `while` loop through `BytecodeVm` (debug build, same machine) | 2.827 s (**same post-phase build with profiling disabled — profiling baseline, not a pre-change build**) | 2.837 s counters on / 2.843 s with one lowering | **Not a speedup — overhead vs same-build profiling-off baseline: $0.997\times$ / $0.995\times$** | counters **−0.35%**, with lowering **−0.55%** (overhead); off mode 0.00% | Observable output (`total`) unchanged; `loop_sites`/lowering verified before return; profiling-off mode skips all counter work |
| **207** | *Per-Package Capability Scope Fast Path* | 500,000 plain function calls through `rb run` (debug build, same machine) | 2.96 s (5-run median) | 2.88 s (5-run median) | **$1.028\times$** | **+2.7% faster** | Output `500000` unchanged; bytecode/codegen untouched; `cargo test --lib` 1009 passed; capability/package/registry suites green |
| **209** | *Expanded SSA IR & Native JIT (unboxed f64/i64, inlined calls, full loops)* | `tight_int_loop` (1M iterations) and `call_loop_500k` (500k direct calls) through bytecode VM / portable IR / x86-64 native JIT (debug, same machine) | Native hit `Native boxed-value limit of 65536 reached` before finishing; portable 1335.04 ms / 709.44 ms; bytecode 5013.57 ms / 4579.83 ms | Native 524.44 ms / 270.01 ms (3-run medians) | **$2.55\times$ / $2.63\times$ vs portable; $9.56\times$ / $16.96\times$ vs bytecode** | tight int **+60.7%** vs portable / **+89.5%** vs bytecode; call loop **+61.9%** vs portable / **+94.1%** vs bytecode | Outputs `499999500000` and `500000` match bytecode/interpreter on both backends; 25 `phase_209_jit_expansion_test` tests green; unboxed bool + recycled float slots keep long int/float/call loops under the 65,536 cap |
| **214** | *Unboxed Numeric Lists & Perceus In-Place Push* | `list_sum_50k` (50,000-element numeric list build + sum, debug `rb run`, same machine back-to-back) | 53.3645 s; 34,804,973,338 bytes allocated | 0.6122 s; 44,426,064 bytes allocated | **$87.17\times$ wall-clock; $783.4\times$ fewer allocated bytes** | **+98.9% faster; −99.87% allocated bytes** | Output `1249975000` unchanged; compile output byte-identical; 19 `phase_214_numeric_list_test` tests green, including long-iterator streaming/mixed fallback, inline-capacity boundary, numeric equality parity, shadowed-`push` fallback, builtin-name shadowing inside questions and constant-rebind edge tests; exact NaN/`-0.0`/i64-bound bits and COW parity on tree-walker and bytecode VM |
| **215** | *Register-Allocated Hot JIT Loops, Hoisted Guards & Recursive-Call Native JIT* | `tight_int_loop`, `call_loop_500k`, recursive `fib_24` through `rb run`, `rb build --native` AOT, and direct native/portable IR (debug build, same machine back-to-back) | `rb run` 0.6904 s / 0.3607 s / 1.3661 s; AOT 0.7103 s / 0.3660 s / 1.3720 s | `rb run` 0.0207 s / 0.0238 s / 1.3846 s; AOT 0.0306 s / 0.0262 s / 0.0240 s | **AOT $23.21\times$ / $13.97\times$ / $57.17\times$ vs baseline; `rb run` $33.35\times$ / $15.16\times$ / $0.99\times$** | tight AOT **+95.7%**; call AOT **+92.8%**; fib AOT **+98.3%**; outputs and bytecode identical | Exact outputs `499999500000`, `500000`, `46368`, `1249975000`; bytecode `cmp` identical on all three target programs; 12 `phase_215_jit_register_loops_test` tests green (including exact step/loop/call-depth Limit parity, zero ABI runtime calls on tight loop, multi-arg/unused-parameter helpers, AOT reload and impure-recursion refusal); final AOT / `rustc -O` ratios 41.8× / 17.1× / 27.4× |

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
  $ target/debug/rb run target/tmp/compiler-old-timed.rb bootstrap/compiler.rbl target/tmp/timed-old-out.rbc
  codegen_seconds 147.343627442

  $ target/debug/rb run target/tmp/compiler-new-timed.rb bootstrap/compiler.rbl target/tmp/timed-new-out.rbc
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

---

### Phase 150: Bytecode Constant Folding & Literal-Branch Pruning
* **Optimization Mechanism**:
  `src/bytecode/codegen.rs` folds a binary expression whose two sides are
  numeric literals into one `PUSH_CONST`, and compiles only the taken arm of an
  `if yes` / `if no`. Division or remainder by zero and non-finite results are
  deliberately left as run-time operations so the VM's refusals are unchanged.
  `bootstrap/compiler.rbl` mirrors both decisions, so stage 2 still emits the
  same bytes as stage 1. The Rust folder memoizes only nodes that *cannot* fold,
  which keeps a left-deep chain with an unfoldable bottom linear without adding
  hash work to the fully-literal common case. The stage-2 folder reuses each
  side's fold result through `compile_expr`, so its walk is linear by
  construction rather than by a node-identity memo.
* **Hardware**: GitHub Actions `ubuntu-latest` runner — AMD EPYC 9V45
  (96-Core, 4 vCPU visible), Linux 7.0.0-1020-azure, x86_64,
  `rustc 1.100.1`, release build with `lto = true`
  (`cargo build --release --bin rb`). The CPU model is read from
  `/proc/cpuinfo` on the same runner.
* **Base tree**: `ae0fbdf` in `/tmp/rb150-base`, built beside the current tree
  with the same `rustc`. Both binaries are warmed once, then nine runs
  alternate the order of the two sides so neither always benefits from the
  page-cache warming of the other. Medians are per side.
* **Workloads**:
  * compile: 20,000 statements of `say 2 + 3 * 4 - 5 / 6 mod 7` (each statement
    is fully literal, so the optimized compiler emits one constant instead of
    ten instructions and a larger file).
  * run: a `repeat 300000 times` loop whose body evaluates the same literal
    arithmetic, precompiled by each side to its own `.rbc`, then run with
    `rb vm` so parse/compile time is excluded.
* **Wall-clock (back-to-back, alternating order, median of nine runs)**:

  | Workload | Base runs (ms) | Current runs (ms) | Median before | Median after | Speedup |
  | :--- | :--- | :--- | ---: | ---: | ---: |
  | compile 20,000 literal statements | 52.462, 50.953, 51.626, 47.465, 50.388, 49.024, 46.374, 46.955, 48.195 | 42.523, 43.184, 45.745, 44.200, 45.644, 46.868, 43.613, 42.891, 42.172 | 49.024 ms | 43.613 ms | $1.12\times$ |
  | run 300,000-iteration literal loop | 384.822, 406.727, 414.726, 389.938, 391.339, 395.373, 390.342, 391.565, 392.692 | 211.321, 215.743, 214.618, 212.870, 214.926, 213.842, 214.444, 215.353, 213.304 | 391.565 ms | 214.444 ms | $1.83\times$ |

  The run multiplier is the important one: the loop executes the folded
  `PUSH_CONST` once per iteration instead of the arithmetic opcodes, so the
  improvement grows with the dynamic instruction count. The compile multiplier
  is smaller because parsing and the rest of codegen dominate; the optimized
  side still wins because it stops recursing into a literal subtree once the
  root folds.
* **Semantic Invariant**: the loop prints `3949999.9999831016` from both
  binaries. A fully literal 2,000-statement file compiles to the same bytes in
  the Rust compiler and `bootstrap/compiler.rbl` (fixed point below), and the
  full suite stays green, including the phase-150 zero-divisor, overflow and
  deep-chain tests.
* **Reproduction**:
  ```bash
  git worktree add --detach /tmp/rb150-base ae0fbdf
  cargo build --release --bin rb --manifest-path /tmp/rb150-base/Cargo.toml
  cargo build --release --bin rb

  # compile workload
  python3 - <<'PY'
  lines = ["say 2 + 3 * 4 - 5 / 6 mod 7" for _ in range(20000)]
  open('/tmp/rb150/compile_many.rb', 'w').write("\n".join(lines) + "\n")
  PY
  /tmp/rb150-base/target/release/rb compile /tmp/rb150/compile_many.rb -o /tmp/rb150/base.rbc
  target/release/rb         compile /tmp/rb150/compile_many.rb -o /tmp/rb150/cur.rbc

  # run workload: compile the loop with each side, then time `rb vm`
  /tmp/rb150-base/target/release/rb compile /tmp/rb150/loop.rb -o /tmp/rb150/loop-base.rbc
  target/release/rb         compile /tmp/rb150/loop.rb -o /tmp/rb150/loop-cur.rbc
  /tmp/rb150-base/target/release/rb vm /tmp/rb150/loop-base.rbc
  target/release/rb         vm /tmp/rb150/loop-cur.rbc
  ```
* **Bytecode Fixed Point** (same machine, same source):
  ```bash
  target/release/rb compile /tmp/rb150/compile_2000.rb -o /tmp/rb150/m2000-stage1.rbc
  target/release/rb run bootstrap/compiler.rbl /tmp/rb150/compile_2000.rb /tmp/rb150/m2000-stage2.rbc
  cmp /tmp/rb150/m2000-stage1.rbc /tmp/rb150/m2000-stage2.rbc && echo identical
  # identical (both files 96035 bytes)
  ```

### Phase 151: Inline Caches for Record Property Sites
* **Optimization Mechanism**: `LOAD_PROPERTY` keeps a direct-mapped, per-VM
  table of up to four record shapes per site. A hit is a slot mask, a site-key
  compare and one `IndexMap::get_index`, so it no longer hashes the field name
  on every read. A shape miss (storage copied by `Arc::make_mut`, a different
  record, or a key that moved) falls back to the dynamic lookup and re-learns
  the offset; a missing field is never cached.
* **Hardware**: AMD EPYC 7763 (4 vCPU visible), Linux 7.0.0-1020-azure,
  x86_64, `rustc 1.100.1`, release build (`cargo build --release --bin rb`).
* **Base tree**: `6cbc444` built beside the current tree with the same `rustc`.
  Both binaries are warmed once; five runs alternate the order of the two sides
  and the figures are per-side medians.
* **Workload**: a record with 200 fields (`f0` … `f199`) and a
  `repeat 100000 times` loop whose body reads `p.f199` 40 times, precompiled by
  each side to its own `.rbc` and run with `rb vm` so parse/compile time is
  excluded (4,000,000 dynamic property reads).
* **Wall-clock (median of five runs, same machine)**:

  | Workload | Base runs (s) | Current runs (s) | Median before | Median after | Speedup |
  | :--- | :--- | :--- | ---: | ---: | ---: |
  | 4,000,000 reads of `p.f199` | 1.87, 1.88, 1.86, 1.86, 1.91 | 1.66, 1.66, 1.66, 1.68, 1.77 | 1.87 s | 1.66 s | $1.13\times$ |
* **Semantic Invariant**: the optimized binary prints the same result as the
  base, the `.rbc` files are byte-identical (`cmp` reports no difference), and
  the record/property suites plus `phase_151_inline_cache_test` stay green.
* **Reproduction**:
  ```bash
  python3 - <<'PY'
  fields = ", ".join(f"f{i}: {i}" for i in range(200))
  body = "\n".join("    set total to total + p.f199" for _ in range(40))
  open('target/tmp/ic_bench4.rb', 'w').write(
      f"set p to {{{fields}}}\nset total to 0\nrepeat 100000 times\n{body}\nend\nsay total\n")
  PY
  target/tmp/rb-before compile target/tmp/ic_bench4.rb -o target/tmp/bench-before.rbc
  target/tmp/rb-after  compile target/tmp/ic_bench4.rb -o target/tmp/bench-after.rbc
  target/tmp/rb-before vm target/tmp/bench-before.rbc
  target/tmp/rb-after  vm target/tmp/bench-after.rbc
  ```

### Phase 152: Inline Small Strings & Lists
* **Optimization Mechanism**: `ValueKind::Text` and `ValueKind::List` now hold a
  24-byte inline payload. `SmallString` keeps up to 24 UTF-8 bytes in a union
  whose last byte marks the heap variant; `SmallList` keeps up to two items in
  the same 24-byte slot and otherwise stores the shared `Vec`. Both payloads
  share one 24-byte slot, so `size_of::<ValueKind>()` stays 32 bytes and every
  scalar (`number`, `yes`, `nothing`) keeps its pre-phase allocation size.
  Short text/list construction now costs one allocation (the `Arc<ValueKind>`
  handle) instead of two; a 25-byte string or a three-item list still spills to
  the heap.
* **De-scope / go–no-go (explicit)**: The phase's original acceptance target was
  inline lists of **up to four elements** with a **20%–35%** wall-clock speedup.
  Four-item inlining is rejected because it would make `ValueKind` 40 bytes and
  grow every scalar allocation; the capacity is capped at two and the target is
  therefore **de-scoped**, not silently re-baselined. The measured result below
  is near parity (0.94×–1.01×, with three/four-item lists 2–6% slower), so the
  wall-clock promise is **not met**. The decision is **GO for the de-scoped
  scope** because the phase still delivers a verifiable structural win the
  allocation tests pin — short text and zero-to-two-item lists allocate once
  instead of twice — with the pre-phase `ValueKind` size unchanged. The union's
  `unsafe` is retained only for that removed second allocation; four-item
  inlining is deferred until a smaller scalar handle makes it allocation-free
  rather than a size regression.
* **Footprint (same machine, `size_of`)**:

  | Type | Before | After |
  | :--- | ---: | ---: |
  | `ValueKind` | 32 B | 32 B |
  | `SmallString` | — (owned `String`) | 24 B |
  | `SmallList` | — (owned `Shared<Vec<Value>>`) | 24 B |
  | `Value` | 8 B | 8 B |

  The inline list capacity is two, not four: two `Value`s plus the length fit
  in 24 bytes, while a four-item array would make `ValueKind` 40 bytes and grow
  *every* scalar allocation. Keeping the scalar footprint fixed is the point of
  this phase; three- and four-item lists remain heap-backed exactly as before.
* **Hardware**: AMD EPYC 7763 (4 vCPU visible), Linux 7.0.0-1020-azure,
  x86_64, `rustc 1.100.1`, release build (`cargo build --release --bin rb`).
* **Base tree**: `40c01f2` (`v0.15.0`, phase 151) built beside the current tree
  with the same `rustc`. Each workload was compiled by each side to its own
  `.rbc`; every pair is byte-identical (`cmp` reports no difference). Seven
  runs per side alternate the order of the two binaries and the table reports
  per-side medians.
* **Wall-clock (median of seven runs, same machine)**:

  | Workload | Base (ms) | Current (ms) | Ratio |
  | :--- | ---: | ---: | ---: |
  | 900k scalar increments | 449.22 | 447.97 | $1.00\times$ |
  | 900k 8-byte text bindings | 777.49 | 771.27 | $1.01\times$ |
  | 900k four-item list bindings | 949.39 | 965.94 | $0.98\times$ |
  | 900k short text concatenations | 719.48 | 720.96 | $1.00\times$ |
  | 900k `uppercase("abc")` | 718.81 | 718.27 | $1.00\times$ |
  | 900k `split("a,b,c,d", ",")` | 872.92 | 929.20 | $0.94\times$ |
  | 900k dynamic four-item lists | 890.85 | 906.46 | $0.98\times$ |
  | 150k six short text concatenations | 368.62 | 369.24 | $1.00\times$ |
  | 150k six four-item list literals | 469.16 | 487.90 | $0.96\times$ |
  | 900k two-item list bindings | 884.74 | 872.23 | $1.01\times$ |
  | 900k empty list bindings | 636.16 | 641.26 | $0.99\times$ |

  Allocation-light loops are dominated by VM dispatch, so the wall-clock gain
  is small. Lists of three or four items are the one regression (2–6%): they
  remain heap-backed but now pay a variant-marker store and branch on access.
  That cost is accepted to keep `ValueKind` at 32 bytes; the allocation tests
  below are the direct measure of what the phase changes.
* **Allocation Invariant**: `tests/phase_152_small_value_test.rs` counts
  thread-local allocations. `Value::Text("redblue")` and a two-item
  `Value::list` allocate exactly one handle; a 31-byte text and a three-item
  list allocate two. The same file pins `size_of::<ValueKind>() == 32`,
  `size_of::<Value>() == 8` and both payloads at 24 bytes.
* **Semantic Invariant**: inline and heap text/list values compare, slice,
  index, hash and mutate identically; the copy-on-write isolation test covers
  both storage kinds; UTF-8 boundaries are tested at 23/24/25 bytes and with
  multi-byte emoji and CJK. `cargo test --lib` and the phase test stay green.
* **Reproduction**:
  ```bash
  # size assertions and allocation counts
  cargo test --test phase_152_small_value_test

  # wall-clock: compile each workload with both binaries, then alternate `rb vm`
  for w in scalar text list text_concat text_builtin list_split list_dynamic \
           text_amp list_amp list2 list0; do
    /tmp/rb152-base/target/release/rb compile /tmp/rb152/$w.rb -o /tmp/rb152/$w-base.rbc
    target/release/rb compile /tmp/rb152/$w.rb -o /tmp/rb152/$w-cur.rbc
    cmp /tmp/rb152/$w-base.rbc /tmp/rb152/$w-cur.rbc
  done
  ```

### Phase 153: O(1) Cycle-Release Marking (regression fix)
* **Finding**: the structural cycle collector marked a candidate on release by
  walking every value an unshared list/record/object/function still held. That
  walk ran on the hot scope/`set_var` release path and was paid even when the
  ended graph was acyclic, so repeatedly releasing a large unshared structure
  added O(subtree) work per release.
* **Fix**: `note_released_value` (`src/value.rs`) now marks the process-wide
  candidate flag in O(1) for any cycle-capable value, shared or unshared. The
  flag is consumed once per run, so the conservative mark lets the single
  O(live) end-of-run pass run instead of paying a per-release traversal. The
  subtree walk (`push_released_edges`) was removed.
* **Hardware**: AMD EPYC 9V74 (4 vCPU visible), Linux 7.0.0-1020-azure, x86_64,
  `rustc 1.100.1`, release build (`cargo build --release --bin rb`).
* **Microbenchmark (same machine, release)**: a root list of 5,000 lists, each
  holding 4 numbers (25,001 nodes total), released 1,000 times. The benchmark
  isolates the release call; construction is outside the timed loop.
  The old subtree walk was run beside the new code in the same binary:

  | Release shape | Before | After | Ratio |
  | :--- | ---: | ---: | ---: |
  | 25,001-node unshared nested list | 284.675 ms / 1,000 (284,675 ns each) | 3.345 µs / 1,000 (3.3 ns each) | **$\approx 85{,}000\times$** |

* **End-to-end list-rebuild (same machine, release)**: 100 iterations rebuilding
  a 20,000-element numeric list, run through `rb vm`. Both trees measured
  0.13 s (median of 7), i.e. construction dominates and the removed walk was not
  a measurable fraction of this shape. There is no end-to-end regression.
* **Semantic invariant**: `rb compile` of the benchmark program is byte-identical
  between the two binaries (`cmp` reports no difference). The end-of-run pass is
  still triggered for a cycle whose only outside root is an unshared list
  (`edge_cycle_rooted_only_in_an_unshared_list_is_collected_at_run_end`), and the
  full Phase 153 suite stays green.

### Phase 157: Perceus In-Place Value Reuse (FBIP)
* **Finding**: the four list transformations answered by `runtime::builtin`
  (`push`, `reverse`, `take`, `skip`) built a fresh heap buffer every time —
  `push` cloned the `SmallList` handle *before* `Shared::make_mut` asked
  whether it was the only owner, so the query always saw two handles and copied.
  Even a literal `push([1, 2, 3], 4)` paid for a replacement buffer.
* **Fix**: a bytecode `CALL` pops its arguments into an owned vector, so the
  VM now hands the handles to `stdlib::builtin_for_owned` /
  `runtime::builtin_owned` instead of lending them as a `&[Value]` slice. The
  four transformations take the list handle (`Vec::remove`), ask
  `SmallList::unique_buffer` — the intrusive header's own uniqueness query —
  and rewrite the buffer in place when this handle is its only owner. A shared
  list is still copied by `Shared::make_mut` before any write, so an alias never
  observes a transformation. The tree-walking VM's `call` owns its evaluated
  argument vector too and asks the same entry point, so the two engines cannot
  drift. Every argument shape the owned path refuses (wrong arity, a non-list, a
  count that is not a number of items) falls through to the shared
  `runtime::builtin_dispatched`, the one definition of every builtin after the
  capability guard and module sub-dispatchers, so the refusal wording is one
  definition and the guard/sub-dispatchers run once per call.
* **Hardware**: AMD EPYC 9V74 (4 vCPU visible), Linux 7.0.0-1024-azure, x86_64,
  `rustc 1.100.1`, debug test build (the measurement is a count, not a clock).
* **Allocation invariant (same machine, same binary)**: a thread-local
  `GlobalAlloc` counter (`tests/phase_157_reuse_test.rs`) counts the
  allocations one transformation makes on a 4-item heap list, against the same
  transformation on the same list with one alias alive:

  | Transformation | Unique handle | Shared handle | Saved |
  | :--- | ---: | ---: | ---: |
  | `push(list, 9)` | 2 | 4 | 2 |
  | `reverse(list)` | 1 | 3 | 2 |
  | `take(list, 3)` | 2 | 4 | 2 |
  | `skip(list, 1)` | 2 | 4 | 2 |

  The two saved allocations are the replacement `Vec` buffer and the intrusive
  header block beside it — the reuse this phase exists to get. The remaining
  allocations are the answer's own `Value` handle (and, for `push`, the `Vec`
  growth from a capacity of four; for `take`/`skip`, the `Value::kinds`
  borrow vector).
* **Program-level invariant**: the same counter now measures whole bytecode
  programs (`edge_a_program_that_transforms_a_fresh_list_allocates_less_than_a_shared_one`):
  `say reverse/push/take/skip([1, 2, 3, 4], ...)` allocates at least the two
  replacement buffer + header allocations fewer than the bound-list spelling
  `set xs to [1, 2, 3, 4]` followed by the same call. This pins the saving for
  inline temporaries; the canonical bound `set x to push(x, 4)` form still
  copies until a codegen last-use move lands (`phases/phase-157/FINDINGS.md`).
* **Bytecode invariant**: the emitted bytecode is unchanged — no opcode, no
  operand, no format version moved. This phase touched only the runtime
  transformation path (`src/value.rs`, `src/runtime.rs`, `src/stdlib.rs`,
  `src/bytecode/vm.rs` call plumbing and `src/interpreter.rs` call plumbing);
  no codegen or bytecode format file was modified, so emitted bytecode is
  identical by construction and S3's fixed point is untouched.
* **Semantic invariant**: `cargo test --lib` (886 passed), the phase test
  (29 passed) and `bytecode_vm_test`, `bytecode_test`, `list_push_test`,
  `list_append_test`, `memory_model_test`, `phase_152_small_value_test`,
  `phase_155_intrusive_rc_test` and `phase_156_drop_insertion_test` stay green;
  every program's printed output is compared against the tree-walking VM in the
  phase test.
### Phase 163: Linear Stage-2 Lexer Columns (`bootstrap/compiler.rbl`)
* **Finding**: the self-hosted compiler's lexer recorded a token's 1-based byte
  column by calling `column_at(src, pos)`, which scanned backwards to the
  previous line break. It was called at every token constructor, so lexing one
  long line cost `O(tokens × line length)` and a single-line generated program
  (large list/JSON literal) dominated stage 2 with redundant byte scans — even
  though stage 2 only reads columns for the terse `let`/`ret` lookahead.
* **Fix**: `lex` now carries the current byte column and advances it by the
  bytes each token consumed; `column_after` resets it on a line break inside a
  token (multi-line text literals). The columns are **byte** columns, while
  stage 1 records **character** columns, so the two diverge after any
  non-ASCII byte on the same line; the lookahead's refusal and parse decisions
  are still unchanged because it compares columns relatively (for example
  `next.column > first.end_column` and `operand.column == next.end_column`),
  so every relative comparison gives the same answer in either unit. Emitted
  bytecode is identical, and lexing is `O(source length)`.
* **Hardware**: Intel(R) Xeon(R) 6973P-C (4 vCPU visible), Linux, x86_64,
  `rustc 1.100.1`, debug build (`cargo test`-built `target/debug/rb`, which runs
  stage 2 through the tree-walking interpreter).
* **Back-to-back same-machine control** (same input, same binary, alternating):

  | Stage-2 compiler | Long single-line `[1, 2, …]` (400 numbers, 1,205-byte line) |
  | :--- | ---: |
  | before (`column_at` per token) | 43.10 s, 44.47 s |
  | after (incremental `column_after`) | 33.16 s, 32.70 s |

  The remaining ~33 s is a separate parser quadratic (`parse_statements` /
  list-element `push` copies), not the lexer; the removed scan accounts for the
  10–12 s delta at this length and grows quadratically with line length.
* **Bytecode fixed point**: both stage-2 variants emit byte-identical `.rbc` for
  the benchmark (`cmp` reports no difference), equal to stage 1's
  `rb compile` output.

### Phase 186: V8-Style Record Shapes (Hidden Classes)
* **Optimization Mechanism**: `LOAD_PROPERTY` now keys its inline cache on the
  record's interned `ShapeId` instead of its per-record field-storage pointer,
  so homogeneous records built with the same field order share cache entries.
  A record grown by one field transitions its shape through the registry, while
  an overwrite updates the value in place and keeps the cached shape valid, so
  the mutate-then-read path avoids re-interning the layout. Shapes retain only
  their own key and parent link (`O(n)` memory for an `n`-field chain) and the
  registry is capped at `MAX_SHAPES = 16384`, past which layouts answer the
  opaque `ShapeId::OVERFLOW` marker.
* **Hardware**: Intel Xeon 6975P-C (4 vCPU visible), Linux 7.0.0-1021-aws,
  x86_64, `rustc 1.100.1`, release build (`cargo build --release --bin rb`).
* **Base tree**: `46fb59e` (`v0.24.0`, phase 182) built beside the fixed phase
  186 tree with the same `rustc`. Each workload was compiled by each side to its
  own `.rbc`; every pair is byte-identical (`cmp` reports no difference). Seven
  runs per side alternate the order of the two binaries and the table reports
  per-side medians.
* **Workloads**:
  - *Homogeneous-record property loop*: eight records with the same three-field
    layout (`{id, value, ok}`), a `repeat 200000 times` loop reading all eight
    `.value` fields (1,600,000 property reads at one shared cache site).
  - *Mutate-then-read loop*: one four-field record (`{x, y, z, w}`), a
    `repeat 500000 times` loop doing `set r.x to total` then
    `set total to total + r.y`.
* **Wall-clock (median of seven runs, same machine)**:

  | Workload | Base runs (s) | Current runs (s) | Median before | Median after | Speedup |
  | :--- | :--- | :--- | ---: | ---: | ---: |
  | 1,600,000 reads across 8 homogeneous records | 0.9477, 0.9443, 0.9231, 0.9299, 0.9296, 0.9253, 0.9148 | 0.8395, 0.8443, 0.8295, 0.8421, 0.8467, 0.8336, 0.8483 | 0.9296 s | 0.8421 s | $1.10\times$ |
  | 500,000 mutate-then-read iterations | 0.6632, 0.6714, 0.6838, 0.6712, 0.6704, 0.6769, 0.6717 | 0.6724, 0.6731, 0.6774, 0.6673, 0.6676, 0.6749, 0.6754 | 0.6714 s | 0.6731 s | $1.00\times$ |

  The homogeneous workload gains about 10% from sharing one shape entry across
  eight distinct record storages. The mutate-then-read workload is at parity:
  the overwrite path keeps the cached shape valid, so the shape key costs the
  same as the old pointer compare and does not re-intern the layout per write.
* **Semantic Invariant**: both binaries print the same answer (`7200000` and
  `500000`), their `.rbc` files are byte-identical, and the record shape,
  property-cache, record-keys, and lib suites stay green.
* **Reproduction**:
  ```bash
  # homogeneous3.rb: 8 same-shape records, 200000 repeats x 8 .value reads
  # mutate_read.rb: {x, y, z, w}, 500000 repeats of set r.x / read r.y
  base-target/release/rb compile homogeneous3.rb -o homogeneous3-base.rbc
  cur-target/release/rb  compile homogeneous3.rb -o homogeneous3-cur.rbc
  cmp homogeneous3-base.rbc homogeneous3-cur.rbc
  base-target/release/rb vm homogeneous3-base.rbc
  cur-target/release/rb  vm homogeneous3-cur.rbc
  ```

### Phase 189: Contiguous In-Place Matrix Kernels (AVX2 + portable scalar)
* **Optimization Mechanism**: every matrix builtin decodes a fresh
  standard-layout `Array2<f64>` from its value, so the elementwise builtins
  (`matrix.add`, `matrix.subtract`, `matrix.multiply`, `matrix.divide`,
  `matrix.scale`) now reuse that owned left buffer in place instead of
  allocating a second output array through the previous `&left + &right` /
  `&array * factor` operators. The contiguous slice loop processes four `f64`
  lanes at a time with `std::arch` AVX2 intrinsics under runtime
  `is_x86_feature_detected!("avx2")`; a scalar loop is the fallback on other
  targets or CPUs without AVX2. Non-contiguous layouts — unreachable from
  decoded matrix values — are refused with a catchable `RuntimeError` and
  covered by `edge_contiguous_kernels_refuse_non_contiguous_layouts`.
  `matrix.matmul` keeps `left.dot(&right)` (matrixmultiply's vectorized dgemm)
  for every product above 64 multiply-adds; only tiny products up to 4x4 use
  the compact contiguous `dense_dot`, where avoiding matrixmultiply setup is
  measured faster. This avoids the large-matrix regression and removes the
  earlier misleading "four-wide scalar auto-vectorization" claim.
* **Hardware**: Intel(R) Xeon(R) Platinum 8573C (4 vCPU visible), Linux,
  x86_64, `rustc 1.100.1`, release build of the lib tests
  (`CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`,
  `avx2` present). Kernel-only measurement: decoded inputs are shared by both
  sides, so the comparison isolates the matrix operation and its output
  allocation; the old operator allocates a result array, the new kernel
  mutates the owned left buffer.
* **Wall-clock (same machine, same binary, back-to-back)**: medians of nine
  batches of three calls after three warmups for elementwise kernels; medians
  of seven batches for tiny dots.

  | Workload | Baseline (`ndarray` operator) | Optimized (in-place contiguous) | Speedup |
  | :--- | ---: | ---: | ---: |
  | 1M-element add | 787.686 µs | 542.680 µs | $1.45\times$ |
  | 1M-element scale | 510.475 µs | 272.000 µs | $1.88\times$ |
  | 100k-element add | 49.923 µs | 17.282 µs | $2.89\times$ |
  | 100k-element scale | 20.163 µs | 13.783 µs | $1.46\times$ |
  | 1024-element add | 234 ns | 82 ns | $2.85\times$ |
  | 1024-element scale | 153 ns | 60 ns | $2.55\times$ |
  | 1x1 dot | 46 ns | 15 ns | $3.07\times$ |
  | 2x2 dot | 50 ns | 20 ns | $2.50\times$ |
  | 4x4 dot | 58 ns | 49 ns | $1.18\times$ |
  | 8x8 dot (kept on `ndarray`) | 79 ns | 148 ns (`dense_dot`) | $0.53\times$ (rejected) |
  | 400x400 dot (kept on `ndarray`) | 2.864 ms | 12.129 ms (`dense_dot`) | $0.236\times$ (rejected) |

* **Semantic Invariant**: every matrix test stays green, including
  `edge_dense_matrix_kernels_match_scalar_baselines`,
  `edge_dense_kernels_propagate_nan_and_handle_empty_or_single_elements`,
  `edge_contiguous_kernels_refuse_non_contiguous_layouts`, NaN refusal and
  one-element matrix tests; float results are plain `f64` operations with the
  same accumulation order as the scalar baseline. No language surface, bytecode
  or error type changed, so `rb compile` output is unchanged by construction.
* **Reproduction**: insert this temporary test in `src/matrix.rs`'s `mod tests`
  and run
  `CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo test --lib --release bench_phase_189 -- --nocapture`:

  ```rust
  #[test]
  fn bench_phase_189() {
      use std::hint::black_box;
      use std::time::{Duration, Instant};

      fn time(mut f: impl FnMut()) -> Duration {
          for _ in 0..3 {
              f();
          }
          let mut samples = Vec::new();
          for _ in 0..9 {
              let start = Instant::now();
              for _ in 0..3 {
                  f();
              }
              samples.push(start.elapsed() / 3);
          }
          samples.sort();
          samples[4]
      }

      let filled = |rows: usize, cols: usize, offset: f64| {
          Array2::<f64>::from_shape_fn((rows, cols), |(i, j)| {
              ((i * cols + j) % 1000) as f64 * 0.001 + offset
          })
      };

      // 1M, 100k and 1024 elements.
      for (rows, cols) in [(1000usize, 1000usize), (100, 1000), (32, 32)] {
          let a = filled(rows, cols, 0.1);
          let b = filled(rows, cols, 0.2);
          let mut left = a.clone();
          let bv = b.as_slice().unwrap();
          let base_add = time(|| {
              black_box(&a + &b);
          });
          let new_add = time(|| {
              dense_binary_in_place(BinaryOp::Add, left.as_slice_mut().unwrap(), bv);
              black_box(&left);
          });
          let base_scale = time(|| {
              black_box(&a * 1.5);
          });
          let new_scale = time(|| {
              dense_scale_in_place(left.as_slice_mut().unwrap(), 1.5);
              black_box(&left);
          });
          println!(
              "{} elements add: {base_add:?} -> {new_add:?}; scale: {base_scale:?} -> {new_scale:?}",
              rows * cols
          );
      }

      // Tiny (1x1, 2x2, 4x4) dots use `dense_dot`; 8x8 and 400x400 are rejected
      // by `MAX_DENSE_DOT_MULTIPLIES` and stay on `left.dot(&right)`.
      for size in [1usize, 2, 4, 8, 400] {
          let left = filled(size, size, 0.1);
          let right = filled(size, size, 0.2);
          let left_values = left.as_slice().unwrap();
          let right_values = right.as_slice().unwrap();
          let base_dot = time(|| {
              black_box(left.dot(&right));
          });
          let dense_dot_time = time(|| {
              black_box(dense_dot(size, size, size, left_values, right_values));
          });
          println!("{size}x{size} dot: {base_dot:?} -> {dense_dot_time:?}");
      }
  }
  ```

### Phase 187: Escape Analysis & Scalar Replacement (SRA)
* **Optimization Mechanism**: `src/bytecode/sra.rs` analyzes each bytecode block
  at frame creation for a binding assigned one record literal whose only uses
  are reads and writes of fields the literal initially has. It emits per-program
  counter offsets, not new instructions: the VM intercepts the literal's key
  pushes, `BUILD_RECORD`, `STORE`, and paired `LOAD`/`LOAD_PROPERTY` or
  `SET_PROPERTY` sites, storing field values in per-frame scalar slots instead
  of allocating a `Fields` map and record handle each time the literal runs.
  Escaping uses (return, list/alias storage, closure mention in any branch,
  unknown/added fields, calls/other blocks) disable the plan and fall back to
  heap records. A property access inside a loop that does not also contain the
  literal also stays on the heap, so long-lived records keep their inline-cache
  fast path. Active records are materialized into the binding target resolved
  at their skipped `STORE` when the frame finishes, fails, or is unwound; a
  candidate whose `STORE` resolves to a local target (including a module-local
  scope or a `for each` turn variable) materializes there and stays inactive.
  Plans also reject loop `exit` offsets that would land on a planned action,
  because `break` transfers to them indirectly without encoding them as
  operands (`top` and `while` exits are already covered as encoded jump
  targets); loop discovery is shared between the VM and analysis through
  `format::loop_sites`. Any candidate name rebound later in the block
  (including by a `for each` turn variable) is rejected by analysis and stays
  on heap records.
* **Hardware**: AMD EPYC 7763 (4 vCPU visible), Linux 7.0.0-1024-azure, x86_64,
  `rustc 1.100.1`, debug test binary.
* **Same-machine allocation control**: counting global allocator around
  `BytecodeVm::run` for a 200-turn loop (`tests/phase_187_escape_test.rs`):
  the plain loop allocated 2,839 times; the scalar-replaced record loop
  allocated 2,868 times (delta +29, one-time frame plan/materialization).
  Before the change the reproduction recorded 6,673 allocations for the same
  record loop versus 2,837 for the plain loop (delta +3,836, about 19.2 per
  turn). Per-turn record allocation overhead is removed; the remaining +29 is
  a constant one-run setup cost over 200 turns.
* **Bytecode fixed point**: the analysis only plans over existing instructions
  and does not modify codegen or encoded `.rbc` bytes, so serialized bytecode
  and self-host byte-parity are unchanged.
* **Semantic Invariant**: `tests/phase_187_escape_test.rs` (30 tests) plus 2
  `bytecode::sra` unit tests and 1 `bytecode::vm` store-target unit test, with
  `cargo test --lib` (1001 passed), are green; escaping records, duplicate
  keys, allocation-counted field-write interception, materialization, unicode,
  nested records, break/skip with active scalars, multi-candidate
  materialization, imported-module local-target binding, and runtime failures
  preserve existing record semantics.

### Phase 191: Hot-Loop Profiling Counters & Verified SSA/IR Lowering Skeleton
* **Optimization Mechanism**:
  Adds per-chunk invocation, per-block invocation and per-loop backedge
  counters used to trigger the verified SSA/IR lowering skeleton once a loop
  reaches its configurable threshold (default 1,000). This is a profiling
  prerequisite rather than a runtime speedup; `with_hot_loop_profiling(false)`
  / `set_hot_loop_profiling(false)` skips all counter work on the interpreter's
  hot path for callers that do not need profiles.
* **Hardware**: GitHub Actions runner — AMD EPYC 7763 64-Core Processor
  (4 vCPU), Linux 7.0.0-1024-azure x86_64, Ubuntu 26.04.1 LTS,
  `rustc 1.100.1`, debug test profile (same machine, back-to-back medians).
* **Measured Timings (5-run median, same program)**:
  All three figures come from the **same post-phase build**. The "profiling
  off" figure is that build's profiling-disabled mode (`with_hot_loop_profiling(false)`),
  used as the overhead baseline; it is **not** a pre-phase build measurement.
  300,000-iteration `while` loop (`set total to total + i`) through
  `BytecodeVm`:
  * Profiling off (same-build baseline): `2.827217964 s`
  * Counters on, lowering disabled (`threshold = 0`): `2.837142407 s`
    (0.35% overhead; $0.9965\times$ relative to the profiling-off mode)
  * Profiling on with one lowering (`threshold = 1`): `2.842876046 s`
    (0.55% overhead; $0.9949\times$ relative to the profiling-off mode)
* **Interpretation**: Phase 191 adds profiling counters and the lowering
  skeleton; it is **not** a speedup phase. The figures above measure the
  enabling overhead, and profiling-off mode removes all counter work from the
  interpreter hot path.
* **Invariant**: Both paths produce `say total` = `44999850000`; the lowered
  block is verified via `verify_function` before its summary is recorded;
  profiling-off mode records zero chunk/block profiles and zero lowerings.
* **Reproduction**: the checked-in example
  `examples/phase_191_hot_loop_overhead.rs` imports
  `redblue::compile_source` and `redblue::bytecode::vm::BytecodeVm`, times
  five runs each with `BytecodeVm::with_hot_loop_profiling(false)`
  (threshold 1), `with_hot_loop_profiling(true)` (threshold 0) and
  `with_hot_loop_profiling(true)` (threshold 1), and prints the medians plus
  overhead percentages. Run it with
  `cargo run --example phase_191_hot_loop_overhead`.

---

### Phase 207: Per-Package Capability Scope Fast Path
* **Optimization Mechanism**: `src/capability.rs` replaces the per-scope
  `PackageCapability` push (String + `Vec<Capability>` allocation, thread-local
  `RefCell` write, and drop-time `retain` scan) on the ambient function-call hot
  path. `enter_function_package(None)` returns `Option<PackageGuard>::None`
  without touching the stack when no outer package scope is active; scopes store
  capabilities as a five-bit mask and ambient scopes borrow the static
  `"program"` name, so no capability list is allocated per scope. Live guards
  invalidated by `reset_package_scopes()` now fail closed instead of exposing
  ambient authority.
* **Hardware**: Intel(R) Xeon(R) 6975P-C (4 vCPU visible), Linux 7.0.0-1021-aws,
  x86_64, `rustc 1.100.1`, debug profile.
* **Same-machine back-to-back control**: 500,000 calls to a plain `add_one(x)`
  function in a `while` loop (`rb run /tmp/opencode/cap_bench.rb`, debug binary,
  before and after on the same machine):
  * Before (5 runs): `2.96, 2.96, 2.97, 3.04, 2.96 s` → median `2.96 s`
  * After (5 runs): `2.95, 2.99, 2.88, 2.86, 2.88 s` → median `2.88 s`
  * Speedup: $2.96 / 2.88 = 1.028\times$ (+2.7% faster)
* **Bytecode fixed point**: the change is runtime-only in `src/capability.rs`
  (plus passing the existing guard type through the interpreter/VM), so codegen
  and serialized `.rbc` bytes are unchanged.
* **Semantic Invariant**: output `500000` is identical before and after; new
  unit tests cover the empty-stack fast path, ambient shadowing inside a
  package scope, and fail-closed invalidation across reset; `cargo test --lib`
  (1009 passed), `remote_registry_test` (32 passed) and `package_security_test`
  (5 passed) are green.

### Phase 209: Expanded SSA IR & Native JIT Backend (Full Loops, Unboxed Floats, Inlined Calls)
* **Optimization Mechanism**:
  Extends the verified SSA IR lowering to retain direct `CALL` operations and
  `DEF_FUNCTION` declarations for a call-aware pass, then inlines pure
  single-block callees at the IR level before verification and native
  emission. The native/portable runtime now keeps booleans (`YesNo`) unboxed
  via `TAG_BOOL`, so loop-comparison results no longer allocate one monotonic
  heap box per iteration and exhaust `MAX_NATIVE_BOXES` at 65,536 loop turns.
  Unboxed `f64` slots use `TAG_FLOAT` with SSE2 arithmetic on x86-64, inline
  safe-integer encoding preserves exact integer results, and OSR block
  compilation uses the same call-aware lowering and inlining. Float slots are
  recycled at loop headers from a liveness root set (variable bindings, live
  SSA values, and the constant pool), so long float loops reuse a bounded slot
  set instead of exhausting the 65,536 cap; genuinely live exhaustion reports
  a float-slot limit error rather than a boxed-value one. Inlined callee
  instructions carry synthetic offsets with their own source spans (mapped
  back to the call offset for OSR deopt), so runtime failures inside an inlined
  callee report the callee body line. The native emitter is Unix x86-64 only
  (SysV argument/stack handling and W^X executable pages);
  `BackendKind::native_supported()` is true only on that target and every
  other platform uses the portable IR evaluator.
* **Hardware**: AMD EPYC 9V45 96-Core Processor (4 vCPU visible),
  Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`,
  debug test profile, same machine back-to-back.
* **Measured Timings (`tight_int_loop`, 1,000,000 iterations; 3-run median, ms)**:
  * Bytecode VM: `5013.5705 ms` (samples `4927.5639`, `5013.5705`, `5038.7959`)
  * Portable IR: `1335.0399 ms` (samples `1328.1737`, `1335.0399`, `1364.3337`)
  * Native x86-64 JIT: `524.4418 ms` (samples `521.2095`, `524.4418`, `532.6999`)
  * Speedups: $1335.0399 / 524.4418 = 2.55\times$ vs portable;
    $5013.5705 / 524.4418 = 9.56\times$ vs bytecode VM.
* **Measured Timings (`call_loop_500k`, 500,000 direct calls; 3-run median, ms)**:
  * Bytecode VM: `4579.8257 ms` (samples `4549.0507`, `4579.8257`, `4580.6673`)
  * Portable IR: `709.4356 ms` (samples `701.0861`, `709.4356`, `729.5149`)
  * Native x86-64 JIT: `270.0099 ms` (samples `265.7526`, `270.0099`, `273.9975`)
  * Speedups: $709.4356 / 270.0099 = 2.63\times$ vs portable;
    $4579.8257 / 270.0099 = 16.96\times$ vs bytecode VM.
* **Before/After Fix**: Before the `TAG_BOOL` unboxing fix, both long native
  loops aborted with `RuntimeError: Native boxed-value limit of 65536 reached`
  before completing. After the fix both complete with exact outputs
  (`499999500000` and `500000`) matching the bytecode VM and tree-walker. A
  70,000-iteration float loop now also completes on both backends by recycling
  float slots at the loop header; before recycling it exhausted the 65,536
  monotonic float-slot table around iteration 65,536.
* **`scripts/bench_vs_rust.py` parity check** (debug `rb run` vs
  `rustc -O`, `--runs 1`, same machine; `rb run` executes the tree-walker, so
  this records the host baseline rather than the JIT path):

  | Benchmark | `rb run` (median) | `rustc -O` (median) | Ratio (`rb / rust`) |
  |---|---:|---:|---:|
  | `tight_int_loop` | 2.4823 s | 0.0011 s | 2282.3× |
  | `call_loop_500k` | 2.3424 s | 0.0018 s | 1270.9× |
  | `fib_24` | 0.5307 s | 0.0009 s | 585.6× |
  | `list_sum_50k` | 39.4290 s | 0.0012 s | 33918.5× |

* **Semantic Invariant**: `cargo test --lib` (1015 passed) and
  `tests/phase_209_jit_expansion_test.rs` (25 tests) pin unboxed float paths,
  mixed int/float loops (including exact integer re-encoding and `-0.0` sign
  preservation), direct-call inlining on both
  backends (including zero-arg, two-arg multi-instruction, parameter-return
  `Copy`, and unary `-`/`not` callees), long int, float, and inlined-call loops
  over the 65,536 slot budget, inlined callee runtime error span parity, OSR
  float/direct-call completion, non-finite float runtime errors, the float-slot
  limit message when slots are genuinely exhausted, refusal of forward or
  conditional calls not dominated by their declarations, and refusal of impure /
  branching / value-observed callees before native emission.
  `phase_192_native_jit_test` (boxed-value limit re-pinned with fresh text
  boxing rather than float slots) and `phase_193_osr_deopt_test` remain green.
* **Reproduction**:
  ```bash
  cargo test --test phase_209_jit_expansion_test
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/debug/rb" --runs 1 \
    --md-out target/tmp/bench_md.md --json-out target/tmp/bench.json
  ```

### Phase 214: Unboxed Numeric Lists & Perceus In-Place Push
* **Optimization Mechanism**:
  `src/value.rs` gives homogeneous numeric lists their own contiguous layout:
  `NumericList` chooses `Vec<i64>` when every value round-trips through `i64`
  (`exact_i64`, excluding `-0.0`, `NaN`, infinities and values outside the exact
  `i64` range) and promotes to `Vec<f64>` otherwise, so a 50,000-number list owns
  one buffer instead of 50,000 `Arc<CycleCell>` element allocations. The storage
  sits in the existing 24-byte `SmallList` union behind a typed `Shared` handle
  (`SMALL_LIST_NUMERIC` marker), keeps copy-on-write through `Shared::make_mut`,
  lazily materialises the boxed `&[Value]` slice view via `OnceLock`, and
  invalidates that cache on every mutation. `src/interpreter.rs` recognises
  `set x to push(x, v)` and appends in place on the uniquely bound variable node
  after evaluating the argument in source order and preserving capability,
  constant, shadowing and alias fallbacks; `src/runtime.rs` and
  `src/bytecode/vm.rs` read list items through `value_at` instead of cloning a
  boxed element per read.
* **Hardware**: AMD EPYC 7763 64-Core Processor (4 vCPU visible),
  Linux x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`, debug profile, same
  machine back-to-back.
* **Same-machine control**: baseline commit `1ef15d3` and the phase-214 tree
  both built in the workspace; the identical `list_sum_50k` program
  (`push` 0..49,999, then `for each` sum) run alternately for 3 samples each:
  * Before: `53.3205, 53.3645, 53.4850 s` → median `53.3645 s`
  * After: `0.6094, 0.6265, 0.6122 s` → median `0.6122 s`
  * Wall-clock speedup: $53.3645 / 0.6122 = 87.17\times$ (+98.9% faster).
* **Allocation reduction**: a counting global allocator wrapping the same
  `list_sum_50k` `Vm::run` measured `34,804,973,338` allocated bytes before and
  `44,426,064` bytes after — $34{,}804{,}973{,}338 / 44{,}426{,}064 =
  783.4\times$ fewer allocated bytes (−99.87%); the 4,000-element push-loop
  allocation test in `tests/phase_214_numeric_list_test.rs` likewise stays
  under 6 MiB.
* **Bytecode fixed point**: the change is runtime/list-representation only;
  `rb compile examples/fizzbuzz.rb` and `rb compile` of the `list_sum_50k`
  program from the baseline binary and the phase-214 binary compare
  byte-identical (`cmp` exit 0).
* **Semantic Invariant**: output `1249975000` matches the baseline and is
  bit-exact for `NaN`, `±Infinity`, `-0.0`, `0.0`, fractional values and the
  `i64` exact-integer boundaries; `tests/phase_214_numeric_list_test.rs` (19
  tests) pins unboxed storage, copy-on-write aliasing and mixed-list fallback,
  empty/singleton lists, integer-to-float promotion bit preservation,
  long-iterator streaming/mixed fallback, the inline-capacity boundary,
  numeric-list equality parity with boxed `Value` semantics, builtins/indexing,
  out-of-bounds and bad-`push` failures (clean errors, no panic), clone/cache
  invalidation, shadowed-`push` fallback for function-scope and top-level
  declarations, top-level builtin-name shadowing on both engines and inside a
  question, constant-rebind refusal, and allocation discipline on both the
  tree-walker and bytecode VM.
* **Reproduction**:
  ```bash
  cargo test --test phase_214_numeric_list_test
  target/debug/rb run target/tmp/list_sum_50k.rbl
  ```

### Phase 210: AOT Native Machine-Code Backend (`rb build --native`)
* **Optimization Mechanism**:
  `rb build --native <source.rbl> -o <bin>` now emits verified bytecode through
  the SSA IR lowerer and the x86-64 native emitter at build time, then embeds
  the resulting machine code, relocation table, and bytecode fallback in the
  native executable trailer (`RBAOT001` payload inside `RBLDEXE1`, protected by
  an FNV-1a checksum). Each absolute runtime trampoline address and loop-header
  liveness-root pointer emitted by the backend is recorded as an AOT relocation
  and patched to the executing process's addresses before the W^X page is
  mapped. Loading reconstructs only verified IR/metadata for the runtime
  helpers and executes the build-time machine code; it does not re-emit machine
  code. Programs outside the verified native subset (for example recursive
  calls or list construction) still build cleanly and fall back to the bytecode
  VM at runtime, preserving parity with `rb run`. The default `--target host`
  artifact keeps its bytecode-only payload.
* **Hardware**: AMD EPYC 9V45 96-Core Processor (4 vCPU visible),
  Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`,
  debug test profile, same machine back-to-back.
* **Measured Timings (`scripts/bench_vs_rust.py --runs 3`, medians)**:
  `rb run` tree-walker vs `rb build --native` standalone AOT executable vs
  `rustc -O`:

  | Benchmark | `rb run` (median) | `rb build --native` AOT (median) | `rustc -O` (median) | AOT / `rb run` | AOT / `rustc -O` |
  |---|---:|---:|---:|---:|---:|
  | `tight_int_loop` | 2.4202 s | 0.5429 s | 0.0006 s | **0.224×** (4.46× faster) | **969.3×** |
  | `call_loop_500k` | 2.8703 s | 0.2790 s | 0.0007 s | **0.097×** (10.29× faster) | **391.2×** |
  | `fib_24` | 0.6209 s | 1.2702 s | 0.0007 s | **2.046×** | **1842.5×** |
  | `list_sum_50k` | 42.4201 s | 45.3450 s | 0.0008 s | **1.069×** | **59415.6×** |

  `tight_int_loop` and `call_loop_500k` ran their build-time emitted x86-64
  machine code (unboxed integer fast paths and inlined direct calls);
  `fib_24` (recursive) and `list_sum_50k` (list construction) exercised the
  bytecode fallback path, which is why their AOT timings track the bytecode VM
  rather than the unboxed native fast path. Samples:
  `tight_int_loop` AOT `[0.5460, 0.5429, 0.5425]` s,
  `call_loop_500k` AOT `[0.2805, 0.2790, 0.2790]` s.
* **Semantic Invariant**: every built artifact matches `rb run` on stdout and
  exit status, including runtime errors whose message must name the original
  failure; corrupt payload magic, header lengths, machine-code bytes, and
  relocation tables are rejected rather than executed or silently replaced by
  the CLI.
* **Reproduction**:
  ```bash
  cargo test --test phase_210_aot_native_test
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/debug/rb" --runs 3 \
    --md-out target/tmp/bench_phase210.md --json-out target/tmp/bench_phase210.json
  ```

### Phase 213: Bytecode VM + OSR/JIT Tiering as the Default CLI Engine
* **Optimization Mechanism**:
  `rb run` and `rb test` now dispatch to `BytecodeVm` with OSR/JIT tiering
  enabled by default, sharing the existing lexer, parser, analyzer, capability
  sandbox, package-import root, say-flush behavior, and diagnostic renderer
  with the tree-walker fallback (`--interpreter`). `scripts/bench_vs_rust.py`
  invokes `rb run` and therefore measures the tiered bytecode CLI path instead
  of the tree-walker. Test-suite execution uses the same default engine while
  coverage collection keeps the tree-walker's instrumentation. The VM also
  treats an unbound receiver in `set Missing.field to value` as the
  tree-walker's no-op after evaluating the value, preserving `SPEC.md` block
  parity and keeping ordinary loads of an unbound variable as errors.
* **Hardware**: Intel Xeon Platinum 8573C (4 vCPU visible),
  Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`,
  release build (`cargo build --release --bin rb`), same machine back-to-back.
* **Measured Timings (`scripts/bench_vs_rust.py`, release `rb run`, 5-run median, ms)**:

  | Benchmark | `rb run` (median) | `rustc -O` (median) | Ratio (`rb / rust`) |
  |---|---:|---:|---:|
  | `tight_int_loop` | 154.6 ms | 0.6 ms | 241.4× |
  | `call_loop_500k` | 80.7 ms | 1.4 ms | 55.9× |
  | `fib_24` | 265.6 ms | 0.8 ms | 337.0× |
  | `list_sum_50k` | 23911.2 ms | 0.9 ms | 27510.6× |

* **Same-Machine Default vs `--interpreter` Control (release, 3-run median, ms)**:

  | Benchmark | Default bytecode + OSR | `--interpreter` | Speedup (`interp / default`) |
  |---|---:|---:|---:|
  | `tight_int_loop` | 152.6 ms | 577.8 ms | **3.79×** |
  | `call_loop_500k` | 79.2 ms | 540.2 ms | **6.82×** |
  | `fib_24` | 266.5 ms | 153.9 ms | 0.58× |
  | `list_sum_50k` | 23876.6 ms | 22755.4 ms | 0.95× |

  The loop and direct-call workloads gain 3.79× and 6.82× respectively from
  the default tiered bytecode engine. `fib_24` has no loop for OSR to tier and
  `list_sum_50k` remains dominated by list-building builtin cost; those two
  workloads are recorded honestly as slower than the tree-walker in this
  release run and remain follow-up optimization candidates rather than hidden
  from the report. The previous phase-209 baseline table measured the debug
  tree-walker on a different host, so the same-machine A/B table above is the
  authoritative engine comparison.
* **Semantic Invariant**: output is identical on both engines for all four
  benchmarks (`499999500000`, `500000`, `46368`, `1249975000`) and the benchmark
  script verifies exact output on every timed run. At the final round-2
  verification snapshot, `cargo test --lib` (1134 passed),
  `tests/differential_test.rs` (85 passed), `tests/doc_blocks_test.rs`
  (30 passed), `tests/spec_conformance_test.rs` (31 passed),
  `tests/phase_213_default_engine_test.rs` (14 passed),
  `tests/phase_208_say_flush_test.rs` (7 passed), `tests/capability_test.rs`
  (19 passed), `tests/coverage_test.rs` (24 passed), `tests/package_cli_test.rs`
  (34 passed), `tests/stdlib_profile_test.rs` (19 passed),
  `tests/package_security_test.rs` (7 passed), and
  `tests/bytecode_vm_test.rs` (86 passed) are green.
* **Reproduction**:
  ```bash
  cargo build --release --bin rb
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/release/rb" --runs 5 \
    --md-out target/tmp/phase213_bench.md \
    --json-out target/tmp/phase213_bench.json
  cargo test --test phase_213_default_engine_test
  ```

### Phase 215: Register-Allocated Hot JIT Loops, Hoisted Guards & Recursive-Call Native JIT
* **Optimization Mechanism**:
  * **Register-resident hot variables**: the x86-64 native emitter keeps the two hottest `Load`/`Store` variable slots in callee-saved `RBP`/`R12` registers for the whole invocation (slots touched by `DeclareConst`/`DropBinding`/`StoreLoopVariable` stay in memory). The prologue loads them from the variable table, `Load`/`Store` operate on the registers directly, calls to helpers and runtime trampolines preserve them by the SysV ABI (the native helper prologue preserves `RBP` and leaves `R12` untouched), and the epilogue flushes both registers back to `state.var_values` before returning so OSR/deopt snapshots and error paths observe the exact current bindings.
  * **Inlined stores and guards**: non-declaration `Store` checks `constant_flags` and writes the variable slot directly, calling `rt_store` only for the constant-assignment error path. Statement steps and loop turns update `steps`/loop counters inline and call `rt_step`/`rt_loop_turn` only when the exact `LimitKind::StepBudget`/`LimitKind::LoopIterations` error is due, preserving the VM's message, label and span. Loop-counter resets write the counter table directly. Inline truthiness handles `nothing`/int/bool and inline integer comparisons produce canonical boolean tags with runtime fallback for mixed/boxed operands.
  * **Multi-block and recursive-call native helpers**: pure recursive call graphs are lowered into native helper routines (and an equivalent portable path) using a new `IrOp::Parameter(u32)` parameter slot, with direct recursive helper calls, ABI argument slots after phi scratch storage, call-depth checks matching the VM's `LimitKind::CallDepth` error, and an AOT `CallDepth` relocation symbol. Existing single-block direct-call inlining remains unchanged, and an impure recursive function is still cleanly refused.
* **Hardware**: AMD EPYC 9V74 80-Core Processor (4 vCPU visible), Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`, debug build (`cargo build --bin rb`), same machine back-to-back. Baseline binary built from commit `94774f8`; phase-215 binary built from the working tree.
* **Measured Timings (`scripts/bench_vs_rust.py --runs 3`, medians, same-machine control)**:

  | Benchmark | `rb run` before | `rb run` after | AOT before | AOT after | `rustc -O` | AOT speedup vs baseline | AOT / `rustc -O` |
  |---|---:|---:|---:|---:|---:|---:|---:|
  | `tight_int_loop` | 0.6904 s | 0.0207 s | 0.7103 s | 0.0306 s | 0.0007 s | **23.21×** | 41.8× |
  | `call_loop_500k` | 0.3607 s | 0.0238 s | 0.3660 s | 0.0262 s | 0.0015 s | **13.97×** | 17.1× |
  | `fib_24` | 1.3661 s | 1.3846 s | 1.3720 s | 0.0240 s | 0.0009 s | **57.17×** | 27.4× |
  | `list_sum_50k` | 3.3917 s | 3.3823 s | 3.3616 s | 3.3721 s | 0.0009 s | 1.00× (unchanged fallback) | 3660.8× |

  `tight_int_loop` and `call_loop_500k` execute the native integer loop path with zero runtime ABI calls in the tight loop (including zero `rt_store` calls); recursive `fib_24` now runs through the native recursive helper path and its AOT executable drops from 1.37 s to 24 ms. `rb run` for `fib_24` has no loop for OSR to tier, so its default-engine timing is unchanged and recorded honestly; `list_sum_50k` remains on the bytecode/list-builtin fallback and is outside this phase. The AOT/`rustc -O` gap narrowed from roughly 1014× / 244× / 1524× at the same-machine baseline to 41.8× / 17.1× / 27.4×; the `<10×` target is not yet reached and remains a follow-up.
* **Bytecode fixed point**: `rb compile` of `tight_int_loop`, `call_loop_500k` and `fib_24` from the baseline and phase-215 binaries compare byte-identical (`cmp` exit 0). All benchmark stdout matches the expected values `499999500000`, `500000`, `46368`, and `1249975000` (list sum unchanged).
* **Semantic Invariant**: `phase_215_jit_register_loops_test` (12 tests) pins native/portable/bytecode parity for recursive `fib_24`, two-argument and unused-parameter recursive helpers, AOT reload, exact step/loop/call-depth `Limit` errors, truthiness for empty/mixed/boxed values, three-variable loops, constant-rebinding refusal and impure-recursion refusal; `phase_192_native_jit_test` (28), `phase_193_osr_deopt_test` (20), `phase_209_jit_expansion_test` (30), `phase_210_aot_native_test` (12) and `phase_213_default_engine_test` (27) remain green.
* **Reproduction**:
  ```bash
  cargo test --test phase_215_jit_register_loops_test
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/debug/rb" --runs 3 \
    --md-out target/tmp/phase215_bench.md --json-out target/tmp/phase215_bench.json
  ```

### Phase 216: Full-Language Fast-Path Integration & Release Benchmark Parity Gate
* **Integration Mechanism**:
  * `src/build.rs` now records the escaped program source as a `source-text`
    trailer field when building an executable artifact, and renders runtime
    diagnostics through `Error::render` with the original `source` path and
    source line. AOT-native executables, bytecode-fallback executables, and
    `rb run` now agree on the full diagnostic (message, `--> path:line:col`,
    source line and caret) instead of the AOT artifact printing only the bare
    `--> line:col` position. Artifacts without the field keep the previous
    formatting fallback. This applies to every Host artifact (including plain
    `rb build --target host`): the full source is intentionally embedded,
    disclosing source in the artifact and scaling artifact size with source
    length in exchange for diagnostic parity. The embedded escaped source is
    capped at 16 MiB (`MAX_EMBEDDED_SOURCE_BYTES`, rejected through the normal
    `Result<_, String>` error path rather than a panic), and
    `rb build --no-embed-source` omits it for distribution builds; `rb help`
    documents both behaviours.
  * `scripts/bench_vs_rust.py` now compares four workloads across the default
    tiered bytecode/JIT engine (`rb run`), the tree-walker (`rb run
    --interpreter`), typed AOT (`rb build --native`), `rustc -O`, and `cc -O2`
    (a missing C compiler is warned about and skipped). Every timed run
    requires the full stdout to equal `<expected>\n` byte-for-byte on Unix
    (on Windows only, `\r\n` is normalized to `\n` before the comparison);
    build output must name the expected `Codegen: aot-native`
    or `Codegen: bytecode-fallback`; `--check` enforces a documented `>= 2.0×`
    (`SPEEDUP_GATE_MARGIN`) speedup over `--interpreter` on every workload
    except an explicit reviewed `EXEMPT_GATE_REASONS` table with documented
    reasons and a per-entry minimum acceptable ratio floor (0.5× for
    `list_sum_50k` JIT/AOT; unknown benchmark names, invalid engines, empty
    reasons and floors outside `(0, 2.0)` are rejected; a ratio below its floor
    is a `GATE FAIL` regression, while a stale exemption whose workload clears
    the margin is ignored and named in the pass line), prints explicit
    `GATE PASS` / `GATE SKIPPED` lines with measured ratios, floors and
    exemption reasons, and emits JSON/Markdown results for the registry. The whole-program
    native path's buffered `say` lines are charged through the same
    `charge_output_budget` limit as the bytecode VM before emission, and the
    in-place push fast path has a tiered default-engine top-level loop test.
* **Hardware**: AMD EPYC 7763 64-Core Processor (4 vCPU visible),
  Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`,
  `cc (Ubuntu 15.2.0-16ubuntu1) 15.2.0`, release build
  (`cargo build --release --bin rb`), same machine back-to-back.
* **Measured Timings (`scripts/bench_vs_rust.py --rb target/release/rb --runs 3 --check`, medians)**:

  | Benchmark | `rb run` JIT (median) | `--interpreter` (median) | JIT speedup | AOT (median) | AOT speedup | `rustc -O` | `cc -O2` | AOT / rustc | AOT / C |
  |---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
  | `tight_int_loop` | 0.0136 s | 0.5867 s | **43.03×** | 0.0227 s | **25.87×** | 0.0009 s | 0.0010 s | **23.9×** | **21.7×** |
  | `call_loop_500k` | 0.0080 s | 0.5409 s | **67.92×** | 0.0168 s | **32.28×** | 0.0016 s | 0.0014 s | **10.2×** | **11.7×** |
  | `fib_24` | 0.0039 s | 0.1394 s | **35.73×** | 0.0130 s | **10.73×** | 0.0010 s | 0.0007 s | **12.9×** | **17.7×** |
  | `list_sum_50k` | 0.1188 s | 0.0687 s | **0.58×** | 0.1247 s | **0.55×** | 0.0012 s | 0.0009 s | **105.7×** | **139.2×** |

  Under the `>= 2.0×` gate margin, dynamic JIT passed on all three native-subset
  workloads: `tight_int_loop` (43.03×), `call_loop_500k` (67.92×) and recursive
  `fib_24` (35.73×, now executed by the whole-program verified native path);
  typed AOT passed on those same three (25.87×, 32.28×, 10.73×), for
  **6 `GATE PASS`** lines total. `list_sum_50k` remains on the
  bytecode/list-builtin fallback (`Codegen: bytecode-fallback`) because its hot
  loop contains a builtin `push` call the native OSR subset rejects; its
  `rb run` 0.1188 s and AOT 0.1247 s vs `--interpreter` 0.0687 s are printed as
  explicit `GATE SKIPPED` lines with the reviewed exemption reasons and their
  0.5× floors (2 skips, 0 failures — both measured ratios 0.58× and 0.55× clear
  the floor, so a regression below 0.5× fails instead of being skipped; the
  in-place fast push path removed the earlier O(n²) churn and
  reduced `rb run` from the previously reported 2.7770 s, but bytecode dispatch still trails the
  tree-walker on this workload, tracked as `[OPEN]` F-216-01 in
  `phases/phase-216/FINDINGS.md`). Both builds reported the expected codegen
  class (`aot-native` for the first three, `bytecode-fallback` for
  `list_sum_50k`) and every timed engine run produced full stdout exactly equal
  to the expected value plus newline (`499999500000\n`, `500000\n`, `46368\n`,
  `1249975000\n`).
* **Semantic Invariant**: `phase_216_fast_path_integration_test` (28 tests)
  pins parity across default bytecode/JIT, `--interpreter`, and AOT artifacts
  for packages/modules/async, closures + `when` patterns + numeric lists,
  try/catch/finally + buffers, native loop/recursion, full runtime-error
  diagnostics including source path/line/caret, legacy artifacts without
  `source-text`, `--no-embed-source` builds, CRLF/backslash/unicode
  `source-text` round-trip parity, and the in-place push fast path on both
  plain and tiered default-engine VMs (including declined multiple-assignment,
  constant, shadowed-`push`, loop-variable, module and mismatched-store-target
  cases, plus clean runtime errors for non-list and wrong-arity `push`);
  `build_target_test` (23),
  `phase_210_aot_native_test` (12), `phase_213_default_engine_test` (27), and
  the library unit suite (`cargo test --lib`, 1139 passed) are green.
* **Reproduction**:
  ```bash
  cargo build --release --bin rb
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/release/rb" --runs 3 --check \
    --md-out target/tmp/bench_release_216.md \
    --json-out target/tmp/bench_release_216.json
  cargo test --test phase_216_fast_path_integration_test
  ```


### Phase 219: Inline Quiet-NaN-Boxed Scalar `Value`
* **Representation Mechanism**:
  * `src/value.rs` replaces the one-word `Value(Arc<ValueKind>)` handle with an
    inline quiet-NaN-boxed `pub struct Value(u64, PhantomData<Arc<CycleCell>>)`
    (still one machine word; the `PhantomData` is zero-sized and ties auto traits
    to the cell). `Number`, `YesNo` and
    `Nothing` live entirely in the eight-byte word; `Nothing` and `YesNo` use
    reserved top-16-bit quiet-NaN tags, all NaN payloads canonicalize to
    `0x7FF8_0000_0000_0000`, and other floats keep their exact IEEE-754 bits
    (including `-0.0`, ±Infinity, subnormals and 53-bit integer boundaries).
  * Constructing, cloning, reading and comparing a scalar touches the heap zero
    times (formerly each scalar allocated an `Arc<ValueKind>`). Heap-backed
    containers still use a shared `CycleCell` node behind the tagged heap
    pointer, preserving shared reads, copy-on-write writes, iterative drop and
    the existing cycle collector.
  * `Value::kind()` returns an owned `ValueKind` snapshot so inline scalars can
    be inspected through the existing enum API; borrow-sensitive hot paths use
    the internal borrowed accessors.
* **Hardware**: Intel(R) Xeon(R) 6973P-C (4 vCPU visible), Linux
  7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`, debug build
  (`cargo build --bin rb`), same machine back-to-back. Baseline binary built
  from commit `12b29c0`; phase-219 binary built from the working tree.
* **Allocation / size result**: `size_of::<Value>() == 8` inside and outside the
  baseline. Scalar construction allocations per value: **1 → 0** for `Number`,
  `YesNo` and `Nothing` (`tests/phase_219_nan_boxing_test.rs` and updated
  `tests/phase_149_allocation_test.rs` pin zero allocations; heap container
  construction still allocates as expected).
* **Measured Timings (`scripts/bench_vs_rust.py --runs 3`, medians)**:

  | Benchmark | `rb run` before | `rb run` after | `--interpreter` before | `--interpreter` after | Interpreter speedup | AOT before | AOT after |
  |---|---:|---:|---:|---:|---:|---:|---:|
  | `tight_int_loop` | 0.0123 s | 0.0113 s | 2.5791 s | 2.1469 s | **1.20×** | 0.0272 s | 0.0261 s |
  | `call_loop_500k` | 0.0074 s | 0.0070 s | 3.1999 s | 2.9260 s | **1.09×** | 0.0230 s | 0.0223 s |
  | `fib_24` | 0.0038 s | 0.0042 s | 0.6906 s | 0.6283 s | **1.10×** | 0.0185 s | 0.0191 s |
  | `list_sum_50k` | 0.7740 s | 0.7474 s | 0.3884 s | 0.3544 s | **1.10×** | 0.7239 s | 0.7179 s |

  The tree-walking engine improved across all four workloads (1.09×–1.20×)
  because scalar construction in hot paths became allocation-free. JIT/AOT
  timings were mostly modest gains, with `fib_24` JIT/AOT within run noise
  (0.90×/0.97×); `list_sum_50k` remains on the documented bytecode fallback.
* **Bytecode fixed point and semantic parity**: `rb compile` of a representative
  program from the baseline and phase-219 binaries produces byte-identical
  `.rbc` files (`cmp` exit 0), and both binaries print the same answers
  (`45`, `9007199254740992`, `yes`) for exact integers, zero comparison and
  a loop. `tests/phase_219_nan_boxing_test.rs` (11 tests) pins size, zero scalar
  allocations, allocation-free heap-text introspection, canonical NaN
  non-equality, exact `-0.0`/±Infinity/53-bit bits, guarded non-finite refusal,
  both-engine parity, `files.create_exclusive` inline-scalar argument handling
  and allocation-free inline `kind_mut`. The three representation-invariant
  tests for heap-address validation, heap-only identity and Send/Sync sharing
  live in the `representation_invariants_tests` unit module in `src/value.rs`;
  the library suite (`cargo test --lib`) is green with 1157 passed.
* **Reproduction**:
  ```bash
  cargo build --bin rb
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb target/debug/rb --runs 3 \
    --md-out target/tmp/phase219_after.md --json-out target/tmp/phase219_after.json
  cargo test --test phase_219_nan_boxing_test \
    --test phase_149_allocation_test --test phase_149_value_size_test
  ```


### Phase 227: Zero-Allocation Reused Loop-Turn Scopes (Both Engines)
* **Reuse Mechanism**:
  * `CapturedScope` now carries a per-scope key-string recycle cache and
    `clear_for_reuse`, `insert_reusing` and `remove_reusing` helpers. An
    uncontested turn scope clears in place (keeping its `IndexMap` allocation
    and key strings) and is reused by the next turn; a scope shared with a
    closure capture is never cleared in place. It is detached or replaced and
    passed through `note_released_scope`, preserving every phase-217 per-turn
    closure capture and cycle-release guarantee.
  * The tree-walking `Vm` pools cleared scopes in `recycled_locals` between
    `pop_scope`/`truncate_locals` and `push_scope`; local writes reuse keys via
    `insert_reusing`, and existing globals update in place (`set_global_str`).
  * The bytecode `BytecodeVm` reuses its loop turn slot via `clear_local_scope`
    and `insert_reusing`, recycles `PendingStore` names across `STORE` runs,
    recycles `Drop`-removed binding keys, and borrows variable names straight
    from the frame chunk (`with_constant_text`) instead of cloning a `String`
    per `Load`/`Store`/`Drop`. Existing globals update in place through
    `set_global_str`. Hot-loop profiling remains enabled by default; the
    allocation test measures both above-threshold turn counts (1100 vs 2100)
    in that default mode so the one-time threshold-1000 lowering allocation
    cancels out, and a dedicated test pins the default-mode behavior.
* **Hardware**: AMD EPYC 7763 64-Core Processor (4 vCPU visible),
  Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`,
  `cc (Ubuntu 15.2.0-16ubuntu1) 15.2.0`, release build
  (`cargo build --release --bin rb`), same machine back-to-back. Baseline
  binaries: `v0.58.6` release built from commit `27dd185` and `v0.58.3` release
  built from tag `v0.58.3`; phase-227 release built from the working tree.
* **Allocation result (counting allocator)**:
  * Before: interpreter range loop `for each i from 1 to N` with two body
    assignments allocated **151** times for 20 turns and **7151** times for
    1020 turns (per-turn scope map + key strings).
  * After: interpreter **18** allocations for 20 turns and **18** for 1020
    turns; bytecode VM in the shipped default hot-loop-profiling mode is flat
    between 1100 and 2100 turns (both above the threshold-1000 one-time
    lowering cost). Both engines are flat across turns.
  * `tests/phase_227_loop_scope_overhead_test.rs` (8 tests) pins the flat
    per-turn allocation behavior on both engines for `for each` range loops and
    `while` loops, pins the default-mode above-threshold allocation behavior,
    plus closure-capture isolation, empty/singleton/unicode turns, recovered
    turns after runtime errors, nested loops/recursion, malformed input, and
    iteration-limit failure assertions.
* **Measured Timings (release, medians)**:
  * Dedicated 1,000,000-turn `for each i from 1 to 1000000` range-scope
    workload with body-local assignment (5 runs):
    `v0.58.6` before **1.1348 s** JIT / **0.5398 s** interpreter; after
    **0.9089 s** JIT / **0.4319 s** interpreter (**1.25×** JIT, **1.25×**
    interpreter); `v0.58.3` (pre-phase-217) **1.1873 s** JIT / **0.6726 s**
    interpreter, so phase 227 beats `v0.58.3` by **1.31×** JIT and **1.56×**
    interpreter.
  * Standard `scripts/bench_vs_rust.py --runs 3 --check` suite (medians):

    | Benchmark | `rb run` JIT before | `rb run` JIT after | `--interpreter` before | `--interpreter` after | AOT before | AOT after |
    |---|---:|---:|---:|---:|---:|---:|
    | `tight_int_loop` | 0.0134 s | 0.0131 s | 0.4370 s | 0.3638 s | 0.0224 s | 0.0225 s |
    | `call_loop_500k` | 0.0082 s | 0.0080 s | 0.4293 s | 0.3687 s | 0.0172 s | 0.0170 s |
    | `fib_24` | 0.0040 s | 0.0040 s | 0.0998 s | 0.0892 s | 0.0135 s | 0.0135 s |
    | `list_sum_50k` | 0.1207 s | 0.1066 s | 0.0603 s | 0.0512 s | 0.1305 s | 0.1096 s |

    The first three standard workloads use `while` loops and show parity with
    `v0.58.3` within run noise; `list_sum_50k` (which includes a `for each`
    summing loop) improved 11.7% JIT / 16.0% AOT. It remains on the documented
    bytecode/list-builtin fallback exemption and its measured ratio against
    `--interpreter` fluctuates at the reviewed 0.50× floor (this check run
    printed `GATE FAIL` for `list_sum_50k` at 0.481× JIT / 0.468× AOT, a
    pre-existing fallback limitation tracked as F-216-01, not a new regression
    from per-turn scope overhead). All six native-subset gate checks passed.
* **Bytecode fixed point and semantic parity**: Runtime-only changes leave
  emitted `.rbc` byte-identical (`cmp` of `rb compile` from the commit
  `27dd185` baseline and the phase-227 binary on a closure-capturing `for each`
  program reports identical), and both engines print identical outputs
  (`[10, 20, 30, 40, 50]` and `9007199254740992`). Phase-217 closure capture
  (67 tests), multiple-assignment (44), module resolution/visibility, cycle
  collector, allocation, and NaN-boxing suites are green; `cargo test --lib`
  reports 1167 passed, 0 failed.
* **Reproduction**:
  ```bash
  cargo build --release --bin rb
  cargo test --test phase_227_loop_scope_overhead_test
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/release/rb" --runs 3 --check \
    --json-out target/tmp/bench_after.json
  ```

### Phase 341: MEM-001 Layer 1 — Inline Scalar Zero-RC Audit & Exit Leak-Verifier Harness

* **Hardware**: AMD EPYC 9V45 96-Core Processor, Linux 7.0.0-1024-azure
  x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`, debug test profile.
* **Scalar baseline (counting allocator + opt-in RC-operation counter)**:
  * Inline `Number` (`42.0`, canonical NaN, `-0.0`, `+0.0`, `+/-Infinity`,
    `2^53`), `YesNo(true/false)`, `Nothing`, `from_kind` scalar variants,
    clones, equality/bit comparisons and drops: **0 heap allocations** and
    **0 heap `Arc` reference-count operations**, with **0 net live `CycleCell`
    nodes** at exit.
  * Instrumentation sanity check: cloning a heap-backed record increments the
    RC-operation counter and dropping both handles increments it again, proving
    scalar zero-RC results are not a disabled counter.
* **Exit leak-verifier baseline** (`LeakVerification::start` / `finish`,
  `leak_verification_snapshot`, CLI `rb run --leak-verify` or
  `REDBLUE_LEAK_VERIFY=1`):
  * Clean programs (scalars, lists, records, closures and division-by-zero
    runtime errors) on both the tree-walker and bytecode VM: **0 net live
    `CycleCell` nodes**, **0 net `TAG_HEAP_INDIRECT` side-table entries**,
    **0 detached `RegistrySlot`s**, balanced indirect counter/table.
  * Intentional leaked self-cycle: verifier fails loudly with **1 net live
    `CycleCell` node** and exact breakdown **`record=1`**; releasing the held
    root and collecting reclaims the node.
  * Value moved from an exited worker thread: verifier reports the retained
    **detached `RegistrySlot`** (1 slot); dropping the moved value and
    collecting prunes it back to 0.
  * Leaked/fabricated indirect side-table entry: verifier reports
    **1 net `TAG_HEAP_INDIRECT` entry**; a counter/table mismatch sets
    `unbalanced=true` and fails the clean check.
* **Default-run overhead control (`scripts/bench_vs_rust.py --runs 5`,
  release `rb`, same-machine before `f8aa0f9` vs after, medians in seconds)**:

  | Benchmark | `rb run` JIT before | `rb run` JIT after | `--interpreter` before | `--interpreter` after |
  |---|---:|---:|---:|---:|
  | `tight_int_loop` | 0.0071 | 0.0072 | 0.1775 | 0.1770 |
  | `call_loop_500k` | 0.0043 | 0.0042 | 0.2226 | 0.2232 |
  | `fib_24` | 0.0026 | 0.0025 | 0.0604 | 0.0572 |
  | `list_sum_50k` | 0.0764 | 0.0728 | 0.0301 | 0.0307 |
  | `awfy_mandelbrot` | 0.0145 | 0.0146 | 0.1559 | 0.1596 |
  | `kostya_matmul` | 0.0025 | 0.0023 | 0.0194 | 0.0189 |

  Every default-run and interpreter median stayed within run-to-run noise of
  the pre-instrumentation baseline (no measurable overhead when the opt-in
  verifier is disabled). The verifier remains off by default behind a single
  initial `LEAK_TRACKING_ENABLED` atomic load on heap paths and no load on
  inline scalars.
* **Tests**: `tests/phase_341_leak_verifier_test.rs` (20 tests), plus unit
  coverage for indirect-entry/unbalanced-counter snapshots, identity-replaced
  entries and CLI flag/environment parsing; all existing NaN-boxing,
  cycle-collector and library suites remain green.
* **Reproduction**:
  ```bash
  cargo test --test phase_341_leak_verifier_test
  cargo test --lib edge_leak_
  cargo test --lib run_options
  cargo build --release --bin rb
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/release/rb" --runs 5
  ```

### Phase 342: MEM-001 Layer 2 — Thread-Local Non-Atomic Rc, Send-Boundary Promotion & Perceus Reuse (FBIP)

* **Hardware (current host)**: Intel Xeon Platinum 8370C (4 online vCPUs),
  Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`.
* **Prior-host benchmark table**: the full-suite table below was recorded on a
  prior host (AMD EPYC 9V45 96-Core Processor, 4 online vCPUs), Linux
  7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`; absolute
  times are not comparable to the current host.
* **Local-mode RC and Send-boundary evidence** (`tests/phase_342_memory_layer2_test.rs`):
  * A single-thread heap `Record`, `List`, `Text`, and `Object` cloned and
    dropped 128 times performs **0 shared atomic fetch_add/fetch_sub operations**
    (`shared_rc_atomic_operations()` delta `0`) and **0 promotions**
    (`rc_promotion_operations()` delta `0`) while the thread-local fast-path
    counter advances; a positive control promoted handle increments the shared
    counter. The owner-biased fast path uses single-writer `local_count` plain
    load/store instructions; only the last local drop takes the gate to elect a
    destroyer, and no `SeqCst` fence or `lock` instruction executes on the
    steady-state local clone/drop path.
  * Weak upgrades (`SharedWeak::upgrade`, `HeapWeak::upgrade`) return `None`
    immediately while an exclusive write guard or detached list-transform shell
    is active — including on the thread that holds the guard — instead of
    spinning on `WRITER_BIT`; same-thread clone/drop while guarded updates the
    local count without deadlocking.
  * Repeated unique in-place mutations (`10,000` record field writes and `500`
    unique list transforms on one node) keep the thread cycle registry at one
    weak handle per allocation and the purple buffer bounded (no linear growth).
  * `Value::promote_for_send()` walks nested list/record/object graphs,
    records promotions once, is idempotent on a second pass, handles actual
    self-referential and two-node mutual cycles without recursion/loss of
    reachability, and makes cross-thread clone/drop and copy-on-write field
    updates use shared atomic counters.
  * `LeakVerification` reports **0** net live `CycleCell` nodes, **0** net
    `TAG_HEAP_INDIRECT` entries, and **0** detached registry slots after
    walker and bytecode channel/parallel producer-consumer programs plus 64
    rounds of single-thread shared-alias stress.
* **Perceus/FBIP reuse evidence** (counting global allocator, serialized):
  * Unique list append inside spare capacity, `set_index`, warm `map`/`filter`,
    unique record/object existing-field updates, long-text append/concat
    inside spare capacity, and inline short-text append allocate **0 extra
    bytes** while preserving `heap_identity`; a heap-list construction positive
    control allocates.
  * Shared handles (`rc > 1`) preserve copy-on-write for list `append`/
    `set_index`/`map`/`filter`, record/object field writes, and text append;
    unique in-place mutations return clean `Error::Runtime` failures for
    out-of-bounds/type-mismatched inputs rather than panicking.
* **Prior-host same-machine benchmark delta** (release `rb`, `--runs 3 --no-c`,
  medians in seconds; baseline tag `v0.59.1` vs current tree with package
  version `v0.59.2`; recorded on the prior EPYC 9V45 host described above):

  | Benchmark | `rb run` JIT before | `rb run` JIT after | `--interpreter` before | `--interpreter` after | AOT before | AOT after |
  |---|---:|---:|---:|---:|---:|---:|
  | `tight_int_loop` | 0.0071 | 0.0068 | 0.1661 | 0.1869 | 0.0106 | 0.0106 |
  | `call_loop_500k` | 0.0042 | 0.0043 | 0.2099 | 0.2101 | 0.0081 | 0.0079 |
  | `fib_24` | 0.0026 | 0.0026 | 0.0573 | 0.0586 | 0.0061 | 0.0063 |
  | `list_sum_50k` | 0.0725 | 0.0719 | 0.0306 | 0.0306 | 0.0730 | 0.0742 |
  | `awfy_mandelbrot` | 0.0138 | 0.0141 | 0.1557 | 0.1556 | 0.0182 | 0.0180 |
  | `kostya_matmul` | 0.0024 | 0.0023 | 0.0182 | 0.0187 | 0.0063 | 0.0060 |

  The standard suite medians stayed within run-to-run noise, so the Layer 2
  gain is measured directly by the zero-atomic-operation/zero-allocation
  counters above rather than by these allocation-light benchmarks.
  The full-suite table above is from the prior EPYC 9V45 host; the focused
  clone/drop benchmark below was re-measured back-to-back on the current host
  (Intel Xeon Platinum 8370C, 4 online vCPUs, Linux 7.0.0-1024-azure x86_64,
  `rustc 1.101.0 (4fe83d837 2026-12-22)`). A
  standalone 5,000,000-iteration `Shared<Vec<u8>>` clone/drop loop compiled
  with `rustc -O -C target-cpu=native` against `v0.59.1`'s `src/intrusive.rs`
  and this tree, interleaved (alternating order) over 9 measured rounds after
  2 warmup rounds, measured medians of **60.586 ms** on `v0.59.1` vs
  **23.582 ms** on this tree (**0.389×**, ~2.57× faster than the baseline's
  per-op `lock inc`/`lock dec` path). Individual rounds: current
  `[23.441, 23.487, 23.533, 23.541, 23.582, 23.628, 23.716, 23.813, 23.849]`
  ms; baseline
  `[60.507, 60.527, 60.562, 60.567, 60.586, 60.591, 60.595, 60.619, 60.645]`
  ms. (An earlier review-round runner was a different 4-vCPU EPYC host, so
  absolute times are not comparable across hosts; the current host measures
  both implementations back-to-back.)
* **Disassembly evidence (steady-state local fast path)**:
  `objdump -d --no-show-raw-insn /tmp/bench342` shows the owner-biased branch
  of `Shared<Vec<u8>>::clone` (`0x1a2e3`–`0x1a314`) uses only
  `mov/cmp/inc` plus the thread-local operation-counter increment, and the
  local branch of `Shared<Vec<u8>>::drop` (`0x1a526`–`0x1a55e`) uses only
  `mov/sub/cmov` plus the TLS increment before branching to the epilogue.
  Neither local block contains a `lock` instruction, `xchg`, `cmpxchg`, or
  fence; the only `lock xadd` in the function prologue is the one-time
  per-thread token claim when the TLS token is still zero (skipped in
  steady state). Slow shared/gate paths retain atomic `lock` operations as
  expected, and `edge_local_heap_clone_and_drop_perform_zero_shared_atomic_operations`
  independently pins the zero-shared-RMW counter delta.
* **Reproduction**:
  ```bash
  cargo test --test phase_342_memory_layer2_test
  cargo test --lib
  cargo build --release --bin rb
  TMPDIR="$PWD/target/tmp" python3 scripts/bench_vs_rust.py \
    --rb "$PWD/target/release/rb" --runs 3 --no-c
  ```

### Phase 284: Iterative List/Record Parser and Jump-Threading Peephole (`bootstrap/compiler.rbl`)

* **Optimization Mechanism**: the self-hosted compiler source moved from
  `bootstrap/compiler.rb` to canonical `bootstrap/compiler.rbl`. Flat statement
  and list accumulation switch from `push` copies to in-place `append`, and
  list literals, record literals, call arguments, callable parameters, import
  lists and when/list/record patterns parse in bounded-depth loops rather than
  one frame per element. Both the Rust codegen (`src/bytecode/codegen.rs`) and
  the stage-2 compiler (`bootstrap/compiler.rbl`) run a forward jump-threading
  peephole at block finalization, retargeting `JUMP`/`JUMP_IF_FALSE` chains past
  duplicate unconditional `JUMP` instructions while preserving loop back-edges
  and `MIGHT_FAIL` handler boundaries.
* **Hardware**: AMD EPYC 9V74 80-Core Processor (4 online vCPUs), Linux,
  x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`, debug `target/debug/rb`.
* **Measured Timings (Back-to-Back Control on Same Machine)**:
  ```bash
  # fixture: N lines of `skip`
  $ target/debug/rb run target/tmp/old_compiler.rb target/tmp/flat1000.rb target/tmp/old1000.rbc
  16.48 s
  $ target/debug/rb run bootstrap/compiler.rbl target/tmp/flat1000.rb target/tmp/new1000.rbc
  11.33 s  (1.45x faster)
  $ target/debug/rb run target/tmp/old_compiler.rb target/tmp/flat2000.rb target/tmp/old2000.rbc
  31.46 s
  $ target/debug/rb run bootstrap/compiler.rbl target/tmp/flat2000.rb target/tmp/new2000.rbc
  21.10 s  (1.49x faster)
  $ cmp target/tmp/new1000.rbc target/tmp/old1000.rbc && echo identical
  identical
  $ cmp target/tmp/new2000.rbc target/tmp/old2000.rbc && echo identical
  identical
  ```
  Both implementations scale linearly from 1,000 to 2,000 flat statements
  (1.86x new, 1.91x old); the canonical `.rbl` loop avoids the per-statement
  `push` copy and remains byte-identical to the legacy baseline on these
  programs. The 10,000-statement fixture compiles under a call-depth limit of
  64 in `edge_ten_thousand_flat_statements_compile_in_bounded_call_depth`, and
  nested `else if` ladders emit zero jump-to-jump targets in
  `edge_nested_else_if_ladders_have_no_jump_to_jump_targets`.
* **Reproduction**:
  ```bash
  cargo test --test bootstrap_selfhost_test edge_ten_thousand_flat_statements_compile_in_bounded_call_depth
  cargo test --test bootstrap_selfhost_test edge_a_long_list_literal_compiles_without_a_frame_per_element
  cargo test --test bootstrap_selfhost_test edge_wide_records_and_objects_do_not_exhaust_call_depth
  cargo test --test bootstrap_selfhost_test edge_nested_else_if_ladders_have_no_jump_to_jump_targets
  cargo test --test bootstrap_selfhost_test edge_a_malformed_nested_else_if_ladder_is_refused_without_bytecode
  ```
