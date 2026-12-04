# Phase 137 — Render Rich Box-Drawing Cards & Frame Layouts in REPL Menus

## What changed
| File | Lines | What |
|---|---|---|
| src/repl/render.rs | +573 −0 | card renderer: Unicode/ASCII frames, terminal-cell width, truncation, env sizing, multiline body splitting |
| src/repl/banner.rs | +33 −10 | expose ASCII/width helpers and add `parse_columns` with a clamped fallback default |
| src/repl/mod.rs | +11 −19 | `.help` command table and `.vars` listing now print inside cards |
| tests/repl_test.rs | +64 −0 | end-to-end Unicode, ASCII fallback, NO_COLOR and multiline-value card assertions |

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
| `edge_card_with_an_empty_body_is_still_closed` | empty |
| `edge_card_ascii_fallback_is_pure_ascii` | unicode / fallback |
| `edge_card_ascii_truncation_marker_is_pure_ascii` | unicode / fallback truncation |
| `edge_card_ascii_minimum_width_still_marks_a_truncated_title` | out_of_bounds / minimum-width truncation marker |
| `edge_card_clamps_zero_and_narrow_width_without_panicking` | out_of_bounds / numeric boundary |
| `edge_card_measures_wide_glyphs_by_terminal_cells` | unicode (wide CJK) |
| `edge_card_truncates_a_title_that_does_not_fit` | out_of_bounds |
| `edge_card_marks_truncated_title_and_body_with_an_ellipsis` | out_of_bounds / visible truncation |
| `edge_card_expands_tabs_and_escapes_controls_to_keep_the_frame_square` | tabs / control characters |
| `card_frames_every_physical_line_of_a_multiline_body` | multiline value / frame integrity |
| `card_treats_crlf_as_a_single_line_break` | CRLF / line-break boundary |
| `edge_parse_columns_rejects_malformed_and_zero_widths` | malformed_input / asserts failure |
| `edge_parse_columns_clamps_a_width_too_large_to_draw` | resource_limit / numeric boundary |
| `edge_help_renders_inside_a_unicode_card` | end-to-end Unicode frame |
| `edge_help_falls_back_to_an_ascii_card` | end-to-end ASCII fallback |
| `edge_vars_renders_inside_a_card_without_ansi_when_no_color` | NO_COLOR / zero ANSI |
| `edge_vars_frames_a_multiline_value_inside_the_card` | end-to-end multiline value |

## Edge-case matrix
- empty — covered: `edge_card_with_an_empty_body_is_still_closed`; `.vars` keeps its "No variables defined." line inside the card.
- singleton — covered: the one-line body card and `.vars` with one binding.
- boundary — covered: minimum width, exact width, and a title that just fits.
- out_of_bounds — covered: widths below `MIN_CARD_WIDTH`, over-long titles, and over-long body lines, with an ellipsis marking what was truncated.
- type_mismatch — N/A: the card takes strings, not language values; `.vars` already types values before rendering.
- numeric_boundary — covered: `0`, negative and non-numeric `COLUMNS` values are rejected and fall back to 80; a valid but enormous width is clamped to `MAX_TERMINAL_WIDTH` (1000).
- unicode — covered: wide CJK glyphs are measured in terminal cells.
- nesting_recursion — N/A: cards do not recurse; body lines are flat strings.
- duplicate_missing_keys — N/A: cards have no key/value model.
- malformed_input — covered: `parse_columns` rejects `""`, `"abc"`, `"0"`, `"-5"`, `"12x"`, and whitespace-only input.
- resource_limit — covered: tabs are expanded and other control characters are escaped before measuring, so no raw control reaches the terminal; `COLUMNS` is clamped so a huge width cannot make card drawing unbounded.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test | 3554 passed, 0 failed (full suite); 748 passed, 0 failed (`cargo test --lib`); 120 passed, 0 failed (`cargo test --test repl_test`) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-137 | PREFLIGHT CLEAN |

## Invariants touched
- None. The language surface, `.rb` extension, `Value` variants and `Error` variants are unchanged.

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
