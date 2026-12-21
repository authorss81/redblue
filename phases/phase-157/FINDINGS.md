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


## [OPEN] The pipeline's auto-ack step pins a SHA that a delivery rebuild invalidates

Out of scope for phase-157 (a runtime list-reuse phase), recorded for its own
phase. Root cause lives in `.github/workflows/rbops.yml`, which AGENTS.md §1.1
forbids this pipeline from editing, so it cannot be fixed here.

`main` is red at `HEAD` on `tests/unreviewed_work_ack_test.rs` before this
phase touches anything:

```
$ cargo test --test unreviewed_work_ack_test
unreviewed-work commits selected: 95 | acknowledged: 95 (26 by the delivery rule)
  | unacknowledged: 1 | stale entries: 1
  | UNACKNOWLEDGED: fe06fa1d613746a718b8459611e8e005aabf2951  resume phase-181: adopt preserved work
  | STALE: a4ff03ffefbf8346e38499c2f34511e3b0f01e0e
```

Sequence, from `git log`:

1. `7b95537 chore(audit): auto-acknowledge delivery commit(s) in
   unreviewed_work_ack_test` ran the workflow's Python block, which found the
   phase-181 delivery commit under its then-current SHA `a4ff03f` and inserted
   `("a4ff03f…", "resume phase-181: adopt preserved work. …")` into
   `ACKNOWLEDGED`.
2. The pipeline then rebuilt that delivery onto a newer parent, so the commit
   object in `HEAD`'s ancestry is now `fe06fa1` (`git show --numstat --format=
   fe06fa1` → `+275/-3`, 9 files, `+221/-3` under `src/`: the same counts the
   `a4ff03f` entry records). `a4ff03f` is no longer an ancestor of `HEAD` —
   `git merge-base --is-ancestor a4ff03f HEAD` exits 1 — but the commit object
   still exists locally, so the fixture tests pass while the real audit fails
   with one unacknowledged commit and one stale entry.

The workflow block only inspects `origin/main..HEAD` and the last 50 commits at
the moment it runs, and it writes the SHA it sees. Every rebuild of a delivery
after that step therefore re-creates exactly this failure, and the next phase
inherits it: one phase has to fix the data before its gate can be green.

Options for its own phase (in the pipeline repo, not here):
- Key the acknowledgement on something a rebuild preserves — the pipeline
  already has the `phase_under_review()` / `DELIVERY_SUBJECT_PREFIXES`
  subject rule for the in-flight phase; a retired phase's delivery needs the
  same subject-keyed treatment (or a recorded `patch-id`), not a raw SHA.
- Have the auto-ack step prune entries whose SHA has left `HEAD`'s ancestry
  and re-pin the current commit carrying the same delivery subject, instead of
  only appending.

Phase-157's diff touches this file for exactly one line of data: the
`ACKNOWLEDGED` entry's SHA is corrected from `a4ff03f` to `fe06fa1` with the
existing reason text, which is the same edit the auto-ack step makes. An
earlier round of this phase had also added a 156-line content-keyed
acknowledgement mechanism (`git patch-id --stable` shell-out,
`CONTENT_ACKNOWLEDGED` allowlist, `audit_head` wiring, two tests) to
`tests/unreviewed_work_ack_test.rs`; that was withdrawn in full as out of
scope — it changed the surface of the audit this phase is judged by, inside an
unrelated optimization phase.
