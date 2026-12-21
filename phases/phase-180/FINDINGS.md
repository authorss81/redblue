# Phase 180 — Findings

## Gate repair: re-point phase-178's rebuilt delivery acknowledgement

`tests/unreviewed_work_ack_test.rs` pins every unreviewed delivery commit in
`HEAD`'s ancestry. The phase-178 delivery `d7d52ba` was rebuilt as `163c9a7`
on top of `fd8feae` (the follow-up test/corpus fix); `d7d52ba` is no longer an
ancestor of `HEAD`, so keeping its acknowledgement entry made the history audit
report it as stale and report `163c9a7` as unacknowledged. That is a gate
failure unrelated to phase-180's documentation edits, but the gate cannot land
without repairing it, so this phase re-points the entry and records the rebuild
in `REBUILT_DELIVERIES` (the same repair phase-137 made for the phase-148
delivery).

Evidence (`git` run in this checkout):

- `git merge-base --is-ancestor d7d52baebb7a963a6f47f764de3cee292fb5a7e3 HEAD` exits `1` (not an ancestor).
- `git merge-base --is-ancestor 163c9a744ee5bd27f15a018af7506e9c132253ee HEAD` exits `0` (on HEAD).
- `d7d52ba`'s parent is `44c120e`; `163c9a7`'s parent is `fd8feae`; `fd8feae`'s parent is `44c120e`, so the rebuild moved only with the intervening test/corpus fix.
- The replaced delivery is pinned by the annotated tag `archive/phase-178-delivery` (`git ls-remote origin refs/tags/archive/phase-178-delivery^{}` returns `d7d52baebb7a963a6f47f764de3cee292fb5a7e3`), not by the `rbops-wip/DELETE_phase-178` branch. A full clone (CI uses `fetch-depth: 0`, which fetches tags) contains the object, and the history repair now fetches `+refs/tags/*:refs/tags/*` alongside `+refs/heads/*:refs/remotes/origin/*` so a shallow clone repaired by the test also obtains the tag. `edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced` verifies that the tag resolves to the replaced commit before checking the object with `git cat-file -e d7d52ba…^{commit}`.

The two commits' deltas match (`+1932/-203`, 6 files, `+1212/-203` under
`src/`), and `git diff d7d52ba 163c9a7` equals the diff between their parents;
`edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced` enforces
both facts at gate time.

The replaced object is pinned by the annotated tag
`archive/phase-178-delivery` on origin, which is what makes the
`git cat-file -e d7d52ba…^{commit}` half of that test hold on a fresh full
clone even if the `rbops-wip/DELETE_*` branches are pruned. The history repair
now fetches tags too, and the test asserts the tag resolves to the replaced
commit. The acknowledgement entry now says so; any future history repair must
re-point the `REBUILT_DELIVERIES` pair before moving that tag, or the audit
turns red for a reason unrelated to the new phase. The repair is recorded as
F-180-02 in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.

## Out-of-scope: `say` lines are dropped when a program ends in an uncaught failure

Reproduction in this checkout:

```
$ printf 'say "x"\nset y to 1 + "a"\n' > say_flush.rb
$ ./target/debug/rb run say_flush.rb
Error: RuntimeError: Cannot add non-numbers
  --> say_flush.rb:2:1
```

`x` never reaches stdout. `Vm::run` (`src/interpreter.rs:2007-2021`) buffers
every `say` in `self.output` and emits it only when `result.is_ok()` or
`runtime::exit_requested()`; an uncaught failure returns before the emit loop,
so every earlier `say` line is silently discarded. `print`
(`src/interpreter.rs:2692-2705`) writes at the statement, which is why the
repaired `SPEC.md` `finally` block uses it. The drop is recorded as F-180-01 in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` rather than changed here: this phase
reconciles documentation, and flushing buffered output on the failure path is
an engine change with its own tests.
