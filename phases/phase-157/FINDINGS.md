# Phase 157 — Findings

## [OPEN] `set x to push(x, v)` still copies for a sole binding (needs codegen last-use move)

Reproduction (bytecode VM):

```redblue
set x to [1, 2, 3]
set x to push(x, 4)
```

`x` is the only user binding, but the compiler emits `LOAD x` to push the
argument onto the stack, which clones `Value` (two handles to the same
`SmallList`). When `CALL` pops the argument and enters
`runtime::builtin_owned`, `unique_buffer()` sees `strong_count == 2` and the
transformation legally copies.

A fix needs a codegen move for the last use of `x` at the call site (and the
same pass in `bootstrap/compiler.rb`), or an opcode that pops the variable
binding instead of `LOAD`ing a clone. Both change emitted bytecode and are
outside this runtime-only phase because they interact with the S3 fixed point
(`tests/bootstrap_selfhost_test.rs` requires byte-identical stage1/stage2
bytecode). The runtime half of Perceus reuse is in place and pinned by
`tests/phase_157_reuse_test.rs`; the compiler half should be its own phase.
