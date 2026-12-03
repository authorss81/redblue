# Phase 128 findings

## Open — loop-body names introduced with `set` are not per-turn on the bytecode VM

`src/bytecode/vm.rs` now gives `for each` / `for ... from` their own per-turn
scope for the loop variable. The scope holds that variable only. A name first
assigned inside the body is not the loop's variable: both engines resolve it to
the enclosing or global scope where it already lives, so a closure over it reads
the last write rather than a per-turn copy. The earlier version of this finding
claimed the tree-walker gives every body-local name a fresh per-turn scope; that
is not so. The analyzers send a first `set` to the program scope
(`analyzer.rs::declare_assigned`) and both runtimes' `set_var` fall through to
the enclosing/global table when no scope already holds the name. This program
answers `2` on both engines, not `1`:

```redblue
set f to nothing
for each i in [1, 2]
    set body_only to i
    set f to to () give back body_only end
end
say f()
```

`edge_a_body_local_set_is_read_live_by_both_engines` pins that parity.

The remaining gap is narrower and currently latent. Inside an inline `module`
body both engines route a body-local `set` to the turn scope (the VM through
`module_depth`, the tree-walker through its last pushed scope). In a
`globals_only` module-file frame the VM writes it to the globals instead, because
`bind` bypasses `set_var` there. Module-file top-level loops are filtered out by
both module loaders (`runtime.rs::module_bindings` and
`bytecode/vm.rs::compile_module` only keep `set`, `constant`, multiple
assignment and `to` declarations), so no module-file loop executes today. If
that filtering is ever lifted, the `globals_only` body-local scope will need the
same per-turn treatment the loop variable already has.

This is out of scope for phase-128, whose finding is specifically the loop
variable bound by the loop statement. It is recorded as `F-128-01` in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`. The broader body-local late binding
itself is tracked separately as `F-128-02`, so the partial resolution of
`F-034-03` is not mistaken for a full fix.
