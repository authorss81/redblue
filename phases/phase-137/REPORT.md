# Phase 137 — Render Rich Box-Drawing Cards & Frame Layouts in REPL Menus

## What changed
| File | Lines | What |
|---|---|---|
| src/repl/render.rs | +1133 −10 | card renderer: Unicode/ASCII frames, terminal-cell width, truncation, env sizing, multiline body splitting, and `card_for(echoes_input, draws_to_terminal, …)` so the leading newline follows stdin while the width follows stdout |
| src/repl/banner.rs | +44 −10 | expose ASCII/width helpers, `parse_columns`, the fallback default, and an injectable `terminal_width_from` |
| src/repl/mod.rs | +22 −19 | `.help` command table and `.vars` listing now print inside cards; `print_card` no longer forms its own second opinion about the session |
| src/error.rs | +108 −96 | shared display-width module: measure display clusters (emoji modifiers, ZWJ sequences, flags) with `unicode-width` and expose `prefix_cells` for cluster-safe truncation |
| tests/repl_test.rs | +119 −0 | end-to-end Unicode, ASCII fallback, NO_COLOR and multiline-value card assertions |
| tests/unreviewed_work_ack_test.rs | +182 −1 | re-pin the phase-148 delivery commit to `3de03f8` (re-created on the v0.8.1 bump from the now-stale `e7988ef`), and add `edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced`: the gate now runs `git show --numstat` and `git diff e7988ef 3de03f8` itself, asserting the +3356/−26 delta (+1569/−24 under `src/`) and that only `Cargo.toml`/`Cargo.lock` version lines differ, instead of trusting the acknowledgement's prose |

The `src/error.rs` change is cross-cutting, not card-only. `text_cells` is the
width primitive used by error carets, the table renderer, and REPL prompts; this
phase replaces the hand-written per-codepoint width ranges with cluster
measurement and adds `prefix_cells`, which `render.rs` reuses for truncation.
ASCII, CJK and combining marks measure as before; emoji sequences now measure as
one glyph instead of the sum of their codepoints, so carets and table padding
land on the same cells the terminal draws.

`render::session_echoes_input` (stdin) now decides a card's leading newline while
`render::session_draws_to_terminal` (stdout) decides its width. An earlier round
had collapsed both onto stdin, so a mixed session such as `echo ':help' | rb` in
a terminal sized its card to its content and let it wrap past the real window.
`render::card_for(echoes_input, draws_to_terminal, …)` keeps the two facts
separate, and `edge_card_sizes_to_stdout_when_stdin_is_a_pipe` pins the mixed
case alongside the interactive and piped leading-newline branch tests.

## Reproduction
Before the change, a piped session printed the menu and bindings as flat lines:

```
$ printf ':vars\n:quit\n' | target/debug/rb
>>> No variables defined.
>>> Goodbye!
```

`src/repl/mod.rs:3432` and `src/repl/mod.rs:3515` printed headings and rows with
`println!`; there was no frame, no width adaptation, and no ASCII fallback.

## Tests added
| Test | Edge class covered |
|---|---|
| `card_draws_a_unicode_frame_around_every_line` | boundary / singleton framing |
| `card_width_uses_columns_in_an_interactive_session_and_natural_width_otherwise` | boundary / both width branches |
| `edge_card_for_an_interactive_session_starts_on_the_current_line` | interactive terminal / no leading blank line |
| `edge_card_for_an_interactive_stdin_with_redirected_stdout_starts_on_a_fresh_line` | mixed session / interactive stdin, redirected stdout needs the leading newline |
| `edge_card_for_a_non_interactive_session_starts_on_a_fresh_line` | piped session / exactly one leading newline |
| `edge_card_sizes_to_stdout_when_stdin_is_a_pipe` | mixed session / piped stdin, terminal stdout width bound |
| `edge_card_with_an_empty_title_still_closes_at_the_requested_width` | empty / title-less frame stays closed at the requested width |
| `edge_card_on_a_pipe_caps_the_width_at_the_terminal_maximum` | resource_limit / piped width cap |
| `edge_card_on_a_terminal_too_narrow_for_a_frame_uses_the_default` | numeric_boundary / undrawable window |
| `edge_card_on_a_terminal_fills_exactly_the_window_width` | boundary / full-width terminal line |
| `edge_card_on_a_narrow_terminal_truncates_the_help_table` | out_of_bounds / narrow-terminal truncation |
| `edge_card_keeps_a_title_that_exactly_fits_without_an_ellipsis` | boundary / exactly-fitting title |
| `edge_card_with_an_empty_body_is_still_closed` | empty |
| `edge_card_ascii_fallback_is_pure_ascii` | unicode / fallback |
| `edge_card_ascii_truncation_marker_is_pure_ascii` | unicode / fallback truncation |
| `edge_card_ascii_minimum_width_still_marks_a_truncated_title` | out_of_bounds / minimum-width truncation marker |
| `edge_card_clamps_zero_and_narrow_width_without_panicking` | out_of_bounds / numeric boundary |
| `edge_card_measures_wide_glyphs_by_terminal_cells` | unicode (wide CJK) |
| `edge_card_measures_emoji_sequences_by_terminal_cells` | unicode (emoji modifiers, ZWJ, flags, newer emoji) |
| `edge_card_truncates_a_title_that_does_not_fit` | out_of_bounds |
| `edge_card_marks_truncated_title_and_body_with_an_ellipsis` | out_of_bounds / visible truncation |
| `edge_card_expands_tabs_and_escapes_controls_to_keep_the_frame_square` | tabs / control characters |
| `edge_card_escapes_bidi_and_format_characters_to_keep_the_frame_square` | unicode (Cf bidi overrides, isolates and marks) |
| `edge_card_expands_a_tab_after_an_emoji_cluster_from_the_glyph_width` | tabs / whole-cluster tab stops |
| `edge_card_width_rejects_a_format_character_in_columns` | malformed_input / format character in `COLUMNS` |
| `card_frames_every_physical_line_of_a_multiline_body` | multiline value / frame integrity |
| `card_treats_crlf_as_a_single_line_break` | CRLF / line-break boundary |
| `edge_parse_columns_rejects_malformed_and_zero_widths` | malformed_input / asserts failure |
| `edge_parse_columns_rejects_non_ascii_and_embedded_whitespace_widths` | malformed_input / non-ASCII digits and embedded whitespace assert failure |
| `edge_card_width_rejects_a_malformed_terminal_width` | malformed_input / `terminal_width` falls back to the default |
| `edge_parse_columns_clamps_a_width_too_large_to_draw` | resource_limit / numeric boundary |
| `edge_help_renders_inside_a_unicode_card` | end-to-end Unicode frame |
| `edge_help_falls_back_to_an_ascii_card` | end-to-end ASCII fallback |
| `edge_a_piped_card_starts_on_a_fresh_line` | piped output / frame alignment |
| `edge_vars_renders_inside_a_card_without_ansi_when_no_color` | NO_COLOR / zero ANSI |
| `edge_vars_frames_a_multiline_value_inside_the_card` | end-to-end multiline value |
| `edge_vars_escapes_a_bidi_override_inside_the_card` | end-to-end bidi override / zero raw controls |
| `edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced` | audit / rebuilt delivery carries the same code (git-verified) |

## Round-1 review fixes

The review's finding 1 was real: `card_for` skipped the leading newline on
`echoes_input` alone, so the fourth combination — interactive stdin beside a
redirected stdout — captured `>>> ╭` because the echoed Enter went to the
terminal while the prompt and card went to the pipe or file. The newline is now
emitted unless `echoes_input && draws_to_terminal`, and
`edge_card_for_an_interactive_stdin_with_redirected_stdout_starts_on_a_fresh_line`
pins that cell. Finding 3 is covered by
`edge_card_with_an_empty_title_still_closes_at_the_requested_width`.

### Independent verification of the phase-148 re-pin

The base this phase resumed onto (`102c006`) carried a stale auto-acknowledgement
for `e7988ef`, which is no longer an ancestor of `HEAD`; the delivery commit now
on `HEAD` is `3de03f8`. Any gate-green tree has to re-pin it. Instead of trusting
the acknowledgement's prose, this round ran the two commands the review named and
recorded their output here:

```
$ git show --numstat --format= 3de03f8
2       2       NATIVE.md
131     0       phases/phase-148/REPORT.md
23      6       src/analyzer.rs
1435    0       src/bundle.rs
7       7       src/bytecode/format.rs
15      7       src/bytecode/vm.rs
10      4       src/interpreter.rs
64      0       src/lib.rs
15      0       src/parser.rs
1536    0       tests/bundle_test.rs
40      0       tests/bytecode_vm_test.rs
78      0       tests/module_system_test.rs
```

That is `+3356/−26` across 12 files, with `+1569/−24` under `src/` — exactly the
delta the acknowledgement records.

```
$ git diff --name-only e7988ef 3de03f8
Cargo.lock
Cargo.toml
```

```
$ git diff --unified=0 e7988ef 3de03f8
-(version = "0.8.0") / +(version = "0.8.1") lines only
```

The only difference between the old and rebuilt delivery is the v0.8.1 release
bump. `edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced` runs
these same commands at gate time, so the equivalence cannot regress silently.

## Edge-case matrix
- empty — covered: `edge_card_with_an_empty_body_is_still_closed`; `.vars` keeps its "No variables defined." line inside the card.
- singleton — covered: the one-line body card and `.vars` with one binding.
- boundary — covered: minimum width, exact width, a title that just fits (`edge_card_keeps_a_title_that_exactly_fits_without_an_ellipsis`), and both width-decision branches (terminal `COLUMNS` vs piped natural width).
- out_of_bounds — covered: widths below `MIN_CARD_WIDTH`, over-long titles, and over-long body lines, with an ellipsis marking what was truncated.
- type_mismatch — N/A: the card takes strings, not language values; `.vars` already types values before rendering.
- numeric_boundary — covered: `0`, negative and non-numeric `COLUMNS` values are rejected and fall back to 80; a valid but enormous width is clamped to `MAX_TERMINAL_WIDTH` (1000); a terminal narrower than `MIN_CARD_WIDTH` falls back to the default because no frame can fit.
- unicode — covered: wide CJK glyphs and emoji sequences (skin tones, variation selectors, zero-width joins, flag pairs, and newer emoji blocks) are measured in terminal cells as one glyph; format characters (`Cf`) such as bidi overrides, isolates and marks are escaped rather than drawn raw, and a zero-width joiner is kept only inside a wide emoji cluster so its sequence stays one glyph.
- nesting_recursion — N/A: cards do not recurse; body lines are flat strings.
- duplicate_missing_keys — N/A: cards have no key/value model.
- malformed_input — covered: `parse_columns` rejects `""`, `"abc"`, `"0"`, `"-5"`, `"12x"`, and whitespace-only input.
- resource_limit — covered: tabs are expanded to the cells a terminal would cross, and other control or format characters are escaped before measuring, so no raw control or bidi override reaches the terminal; `COLUMNS` is clamped so a huge width cannot make card drawing unbounded; a piped card is capped at `MAX_TERMINAL_WIDTH` so one long value cannot pad every row to its length.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 770 passed, 0 failed (this fix round, including the four card placement branch tests and the malformed-width failure test) |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed (this fix round, after re-pinning the phase-148 delivery commit and adding the rebuild-equivalence test) |
| cargo test --test repl_test | 122 passed, 0 failed (this fix round, including the end-to-end bidi regression) |
| cargo test (full `--all-targets`) | **not re-run on this exact tree by this fix round** — the dispatcher runs the full gate immediately after handoff. The last full run observed in this environment, not re-derived here, reported 3678 passed, 0 failed. |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-137` (bare command, base = `HEAD`) | PREFLIGHT CLEAN — diff `+149/−16`, 3 new Rust tests (all `edge_*`, one failure-asserting); report/section checks pass. The only warning is the pre-existing under-claimed test-count line, which does not fail the gate. |
| `RBOPS_PREFLIGHT=1 RBOPS_BASE_REF=102c006 ../rbops/verify.sh phase-137` (the dispatcher's recorded `.base`) | PREFLIGHT CLEAN — diff `+1902/−136`, 38 Rust tests, 34 `edge_*` tests, 19 failure-asserting; report/section checks pass. This is the base `cmd_run` recorded in `phases/phase-137/.base`, so it is the diff the full gate uses. |

## Invariants touched
- The language surface, `.rb` extension, `Value` variants and `Error` variants are unchanged.
- `src/error.rs` is a shared display-width module, so its blast radius reaches
  error carets, tables and REPL prompts, not just cards. The change keeps the
  same public signatures and the same widths for ASCII, CJK and combining
  marks; it only makes emoji and flag sequences measure as one display cluster
  instead of the sum of their codepoints.

## Known gaps / follow-ups
- Card titles are intentionally plain text, not painted with `Paint::Heading`.
  The card measures and truncates its title by terminal cells, and an ANSI
  sequence has no width, so painting before layout would break the frame at a
  narrow terminal. A caller that needs a coloured title should paint the
  finished card instead.
- `.inspect` still prints its two lines without a card. It was left unchanged because
  the existing end-to-end contract asserts the adjacent `counter: 7\nType: number`
  lines; framing them would break that test, and this phase's definition of done
  names `.help` and `.vars` only.
