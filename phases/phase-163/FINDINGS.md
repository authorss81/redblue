# Phase 163 — Out-of-Scope Findings

## 1. Stage-2 compiler does not know the terse `let`/`ret` statement aliases

**Location:** `bootstrap/compiler.rb:690-691` (keyword table), `bootstrap/compiler.rb:892-905` (statement dispatch)

This phase adds positional terse statement aliases to the Rust parser
(`src/parser.rs:657-662`): `let x = value` builds the same `Statement::Set` as
`set x to value`, and `ret [expr]` builds the same `Statement::GiveBack` as
`give back [expr]`. The keyword table in `bootstrap/compiler.rb:690-691` has
no `let`/`ret` entry, and its `parse_statement` dispatch at
`bootstrap/compiler.rb:892-905` only handles `say`/`print`/`set`/`constant`,
so stage 2 reads `let`/`ret` as ordinary identifiers instead of terse
assignments and returns. A program produced by `rb format --style=terse`
therefore parses in the Rust engine and is rejected (or read differently) by
the Redblue-written compiler, violating AGENTS.md §7's two-engine agreement
rule.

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
nodes stage 1 builds.

**Why this phase does not fix it here:** the Rust lookahead is spelled with
token columns (`src/parser.rs:939-943` distinguishes `ret -1` from `ret - 1`
by `next.column > first.end_column`, and the mixed-delimiter diagnostics are
part of the accepted surface). The bootstrap lexer emits tokens with `k`/`l`
only (`bootstrap/compiler.rb:585`, `:654`, `:680`) and records no column, so
mirroring the rules requires adding column spans across the bootstrap lexer
and then duplicating the lookahead plus all mixed-delimiter diagnostics in the
Redblue parser. That is a lexer + parser change in the self-hosted compiler,
outside this phase's single responsibility (Rust parser/formatter/CLI) and
untestable locally because bootstrap differential suites are CI-only.

**Required follow-up phase:** add column spans to the bootstrap lexer tokens
and `let`/`ret` statement arms to `bootstrap/compiler.rb` mirroring
`terse_let_ahead`/`terse_ret_ahead` and `parse_terse_set`/`parse_terse_ret`
bytecode-for-bytecode (tracked as F-163-01 in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`, `[BLOCKED_BY_CORE]`).

**Status:** `[BLOCKED_BY_CORE]` — recorded; no hack in this phase.
