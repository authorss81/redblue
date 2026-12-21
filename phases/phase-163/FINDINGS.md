# Phase 163 — Out-of-Scope Findings

## 1. F-163-01 — Stage-2 terse `let`/`ret` statement aliases — `[RESOLVED by phase-163]`

**Location:** `bootstrap/compiler.rb:1151` (`parse_terse_set`),
`bootstrap/compiler.rb:1244` (`parse_terse_ret`),
`bootstrap/compiler.rb:1294-1310` (`parse_statement` terse dispatch),
`tests/bootstrap_selfhost_test.rs:790`
(`edge_terse_alias_programs_compile_identically_in_stage2`).

**Original concern:** `bootstrap/compiler.rb` had no statement arms for the
terse `let`/`ret` aliases this phase added to the Rust parser
(`src/parser.rs`), so a program produced by `rb format --style=terse` would be
accepted by stage 1 but rejected or mistranslated by the Redblue-written stage-2
compiler.

**Resolution:** `[RESOLVED by phase-163]`. The self-hosted compiler now has the
same terse statement dispatch as stage 1, using the same lookahead
(`terse_let_alias_ahead` / `terse_ret_alias_ahead`). `parse_terse_set` builds the
same `set` / `setproperty` / `setmultiple` nodes as `parse_set`, and
`parse_terse_ret` builds the same `return` node as `parse_return`; the
mixed-delimiter, `==`, arity-mismatch and duplicate-target forms are refused
with matching diagnostics. `edge_terse_alias_programs_compile_identically_in_stage2`
pins stage-1/stage-2 byte-identical `.rbc` output for terse `let`, `ret`, bare
`ret`, negative `ret`, guarded `ret (at[0])`, `ret expect`, multi-target `let`,
property `let`, `let this.x`, and English variables named `let`/`ret`, and pins
clean stage-2 refusal (no `.rbc` left) for each malformed terse form.

`edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word` still pins
the guard's false-positive boundary: ordinary English statements about
variables named `let`/`ret` (`ret at 0`, `let + 1`, `ret - 1`, `let at 0`) are
not mistaken for aliases.

**Status:** `[RESOLVED by phase-163]` — no follow-up work remains for F-163-01.
