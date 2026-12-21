# Phase 163 — Out-of-Scope Findings

## 1. Stage-2 compiler does not know the terse `let`/`ret` statement aliases

**Location:** `bootstrap/compiler.rb:733-734` (keyword table), `bootstrap/compiler.rb:1082` (statement dispatch, terse refusal at 1091-1102)

This phase adds positional terse statement aliases to the Rust parser
(`src/parser.rs:657-662`): `let x = value` builds the same `Statement::Set` as
`set x to value`, and `ret [expr]` builds the same `Statement::GiveBack` as
`give back [expr]`. The keyword table in `bootstrap/compiler.rb:733-734` has no
`let`/`ret` entry, and its `parse_statement` dispatch starting at
`bootstrap/compiler.rb:1082` has no `let`/`ret` arm. Without a guard stage 2
would read `let`/`ret` as ordinary identifiers instead of terse assignments and
returns, so a program produced by `rb format --style=terse` parses in the Rust
engine but is rejected (or read differently) by the Redblue-written compiler,
violating AGENTS.md §7's two-engine agreement rule.

Reproduction:

```redblue
to answer()
    let x = 5
    ret x
end
say answer()
```

Stage 1 runs this and prints `5`. Stage 2 has no statement arm for the
leading identifiers `let`/`ret`, so it cannot build the `Set`/`GiveBack`
nodes stage 1 builds. This phase now refuses both by name instead of
silently mistranslating them (see below).

**Why this phase does not fix it here:** the Rust lookahead is spelled with
token columns (`src/parser.rs:939-943` distinguishes `ret -1` from `ret - 1`
by `next.column > first.end_column`, and the mixed-delimiter diagnostics are
part of the accepted surface). This phase adds token columns (`c`) to the
bootstrap lexer, tracked incrementally by `column_after` at
`bootstrap/compiler.rb:424` (no per-token rescan of the line prefix), and
mirrors the lookahead only to refuse the terse aliases by name; teaching stage
2 to build the `Set`/`SetMultiple`/`SetProperty`/`GiveBack` nodes and all the
mixed-delimiter diagnostics is a statement/codegen change in the self-hosted
compiler, outside this phase's single responsibility (Rust
parser/formatter/CLI) and untestable locally because bootstrap differential
suites are CI-only.

**Exclusion from the S2 corpus:** Until that follow-up lands, terse-alias
sources are explicitly excluded from the S2/S3 corpus.
`tests/bootstrap_selfhost_test.rs::edge_terse_alias_sources_are_excluded_from_the_stage2_corpus_and_refused`
walks `corpus/`, `examples/`, `modules/` and `bootstrap/` recursively, reads
every `.rb`/`.rbl`/`.redblue` source, and asks the Rust parser which lines it
read through the terse `let`/`ret` arms (so `ret at 0` and `let + 1` — ordinary
English statements about variables named `ret`/`let` — are not mistaken for
aliases); it also pins stage 2's refusal of the reproduction above by name
(``the terse `let ... =` assignment is not compiled yet; run programs that use
one with 'rb run'``, no `.rbc` written) rather than silently compiling it as the
expression sequence `let` then `x = 5`. Its `ret` arm is refused the same way
(``the terse `ret` return is not compiled yet; run programs that use one with
'rb run'``). Including `bootstrap/compiler.rb` keeps a terse alias out of the
self-hosted compiler source the fixed-point gate compiles.
`edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word` pins the
guard's false-positive boundary directly. Adding `let`/`ret` to stage 2 is the
follow-up that removes the exclusion.

**Required follow-up phase:** add `let`/`ret` statement arms to
`bootstrap/compiler.rb` mirroring
`terse_let_ahead`/`terse_ret_ahead` and `parse_terse_set`/`parse_terse_ret`
bytecode-for-bytecode (tracked as F-163-01 in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`, `[BLOCKED_BY_CORE]`).

**Status:** `[BLOCKED_BY_CORE]` — recorded; no hack in this phase.
