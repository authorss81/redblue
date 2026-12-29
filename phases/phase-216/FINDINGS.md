# Phase 216 Findings

## 1. Default bytecode engine still trails the tree-walker on `list_sum_50k`

**Location:** `src/bytecode/vm.rs` (`try_fast_push_store`, OSR lowering of
builtin `push` loops) and `scripts/bench_vs_rust.py` (`list_sum_50k` exemption).

**Reproduction:**

```bash
cargo build --release --bin rb
cat > /tmp/list_sum_50k.rbl <<'EOF'
set items to []
set i to 0
while i < 50000
    set items to push(items, i)
    set i to i + 1
end
set total to 0
for each v in items
    set total to total + v
end
say total
EOF
python3 scripts/bench_vs_rust.py --rb target/release/rb --runs 3 --check
```

**Measured on the phase-216 release build (3-run medians):**

| Engine | Median | vs `--interpreter` |
|---|---:|---:|
| `rb run` (default bytecode) | 0.1188 s | 0.58× |
| `rb run --interpreter` | 0.0687 s | 1.00× |
| `rb build --native` (bytecode fallback) | 0.1247 s | 0.55× |

The phase-216 `try_fast_push_store` fast path removes the per-iteration
copy-on-write clone: the original phase-216 report recorded 2.7770 s for
`rb run` and 2.7744 s for the fallback AOT executable, and the tiered
default engine does reach the fast path on its top-level frame
(`edge_push_fast_path_runs_on_the_tiered_default_engine_top_level_loop`).
Even so, the bytecode VM's per-instruction dispatch and list-builtin handling
still make this workload slower than the tree-walker, and because the hot loop
contains a builtin `push` call the verified native OSR subset rejects it
(`rb build --native` reports `Codegen: bytecode-fallback`). The `--check` gate
therefore keeps an explicit reviewed exemption for `list_sum_50k` JIT/AOT
rather than reporting a false pass, with a 0.5× minimum acceptable ratio floor
on each entry so the review waiver waives only the 2.0× target and a further
regression below 0.5× still fails the gate; closing this remaining gap (for example by
lowering/inlining a grow-list push loop natively or specializing the bytecode
loop path) belongs in a follow-up performance phase.
