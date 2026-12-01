# phase-115 FINDINGS

Work found while adding the grammar conformance guard that does **not** belong
to this phase. Recorded for the auditor, per AGENTS.md § 1.7. Nothing below was
fixed in the parser or `SPEC.md`; §3's documentation drift is now stated
truthfully and pinned by the guard, while the underlying parser limitation
remains open.

## 1. `SPEC.md` still shows the `record { … }` spelling

`SPEC.md:112` writes:

```redblue
set person to record {
    name: "Alice",
    age: 30
}
```

The parser reads a record literal as `{ … }`, with no leading word:
`set person to record {` is `AnalyzerError: Unknown variable 'record'`.
`docs/GRAMMAR.md` §1.4 has been corrected in this phase to
`record_literal = '{' [ property { ',' property } ] '}'`; `SPEC.md` was left
alone because it is outside this phase's `docs/` scope and because changing it
would shift every `doc_blocks_*` key for `SPEC.md`.

Reproduction:

```
$ printf 'set person to record {\n    name: "Alice"\n}\n' > t.rb && rb run t.rb
Error: AnalyzerError: Unknown variable 'record'
```

## 2. `isnt` is still documented as an inequality spelling

`docs/GRAMMAR.md` §1.5 lists `'isnt'` among the inequality spellings.
`isnt` is not reserved and the parser has no arm for it, so `say 1 isnt 2` is
`AnalyzerError: Unknown variable 'isnt'`. The grammar now carries a structured
partial Not Implemented note naming the spelling, and the conformance guard
pins the alternative with a refused sample and requires that note, so it is
exercised rather than silently skipped; the parser still does not implement it,
which remains an open promise. Phase-113 recorded the same gap in
`phases/phase-113/FINDINGS.md` §2.

Reproduction:

```
$ printf 'say 1 isnt 2\n' > t.rb && rb run t.rb
Error: AnalyzerError: Unknown variable 'isnt'
```

## 3. Record literals only parse when the braces and fields share a line

`set r to {a: 1}` parses, but

```redblue
set r to {
    a: 1
}
```

is `ParserError: Expected field name` at the opening brace. The grammar now states
the one-line restriction beside `record_literal` and the conformance guard pins
the multiline refusal with a refused sample, so the document no longer claims a
form the parser refuses. The parser limitation itself is unchanged and a fix
belongs to whoever owns record literals. Recorded as F-115-03 in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.

Reproduction:

```
$ printf 'set r to {\n    a: 1\n}\n' > t.rb && rb run t.rb
Error: ParserError: Expected field name
```

## 4. `&&` and `||` are still documented as logical operator spellings

`docs/GRAMMAR.md` §1.5 lists `'&&'` under `and_op` and `'||'` under `or_op`.
Neither spelling is read by the lexer, so `say yes && no` and `say yes || no`
are refused. The grammar now carries a structured partial Not Implemented note
naming each spelling, and the conformance guard pins both with refused samples
and requires a note for every refused standalone alternative; the parser still
does not implement them. Phase-115 records the gap rather than changing the
lexer. Recorded as F-115-04 in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.

Reproduction:

```
$ printf 'say yes && no\n' > t.rb && rb run t.rb
Error: LexerError: Unexpected character '&'

$ printf 'say yes || no\n' > t.rb && rb run t.rb
Error: LexerError: Unexpected character '|'
```
