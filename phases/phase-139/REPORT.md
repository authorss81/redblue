# Phase 139 — Upgrade Multi-Line REPL Prompts with Line Numbers & Block Glyphs

## Reproduction (before any change)

```bash
printf 'repeat 1 times\n    if 1 is greater than 0 then\n        say "NESTED"\n    end\nend\n:quit\n' | target/debug/rb
```

The continuation prompt was `..  2 ` (two dots, two spaces), not the roadmap's
`... 2 ` three-dot block marker. The finding's literal claim that the prompt is
a *static* `... ` was already superseded by phase-055, which added numbering;
what remained of phase-139's goal was the roadmap's three-dot continuation
shape. `debug_repl.rs` carried the same two-dot shape.

## What changed
| File | Lines | What |
|---|---|---|
| src/repl/mod.rs | +3 −3 (production) | `prompt_for_next_line` emits `... N ` for an open block; prompt docs updated |
| src/repl/debug_repl.rs | +1 −1 | the sub-REPL's block continuation uses the same `... N ` shape |
| src/repl/mod.rs | +68 −3 (tests) | nested, empty-continuation and unclosed-string prompt tests; existing pinned prompts moved to the new shape |
| tests/repl_test.rs | +7 −7 | end-to-end prompt needles and prose moved from `..  N` to `... N` |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_nested_blocks_are_numbered_from_the_continuation_prompt | nesting/recursion |
| edge_an_empty_continuation_line_does_not_consume_a_number | empty |
| edge_an_unclosed_string_is_a_parse_error_not_a_continuation | malformed input; asserts a failure (`parse_only(...).is_err()`) |

Existing tests updated, not weakened: `a_block_is_read_at_a_prompt_numbered_by_the_line_of_the_block`
and `a_block_is_read_at_a_prompt_that_numbers_its_continuations` now pin the
three-dot prompt, with the same assertion strength as before.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 778 passed, 0 failed |
| cargo test --test repl_test | 123 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-139 | pass (PREFLIGHT CLEAN) |

## Invariants touched
- None. The language grammar, `.rb` extension, `Value`, and `Error` variants are
  unchanged; only the display text of the REPL continuation prompt changed.

## Test matrix rows
| Row | Status |
|---|---|
| empty | covered — a blank line inside a block is skipped, so numbering does not skip or repeat |
| singleton | covered — the existing one-body-line block test pins the single continuation `... 2 ` |
| boundary | covered — `... 2 ` and `... 3 ` each appear once and `... 4` never for a three-line block |
| out_of_bounds | N/A — the number is derived from `multiline_buffer.len()`, never an index |
| type_mismatch | N/A — no typed input flows through the prompt formatter |
| numeric_boundary | N/A — line counts are small `usize` buffer lengths; the existing 40-line block test covers the long side |
| unicode | N/A — this change does not alter prompt text supplied by the user; existing `:prompt` unicode tests are untouched |
| nesting_recursion | covered — a `repeat` containing an `if` numbers lines 2..5 sequentially |
| duplicate_missing_keys | N/A — no keys are read or written |
| malformed_input | covered — an unterminated string is a parse error at the primary prompt, not an open block |
| resource_limit | N/A — the existing `MAX_BLOCK_LINES`/`MAX_BLOCK_BYTES` guards are not changed by a display-only prompt edit |

## Known gaps / follow-ups
- The phase's evidence text (`src/repl/editor.rs` static `... `) is stale: numbering
  already existed from phase-055 and the prompt is built in `src/repl/mod.rs`.
  The remaining roadmap requirement, the `... N ` shape, was implemented here.
