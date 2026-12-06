# Phase 140 — Extend REPL Theme Engine with Multi-Palette Presets & Live Swatches

## What changed
| File | Lines | What |
|---|---|---|
| src/repl/style.rs | +254 −20 | Added Monokai, Dracula, Nord, Solarized Dark, Gruvbox and Sunset presets; expanded `Theme::ALL` to 9; added nearest-name suggestions to unknown-theme errors. |
| src/repl/mod.rs | +148 −0 | `.themes` rows now include live colour-block swatches before each labelled role; added palette/switching/suggestion edge tests. |
| SPEC.md | +32 −12 | Documented all nine themes, the swatch card and actionable typo suggestions. |
| README.md | +23 −11 | Documented the new presets and swatch card. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_themes_card_lists_all_six_new_presets_with_swatches | singleton / boundary — every named preset appears in the card with swatches |
| edge_themes_swatch_card_emits_no_escapes_when_colour_is_off | empty / nothing — NO_COLOR/colour-off path emits no escapes |
| edge_switching_theme_updates_keyword_string_and_error_styles | boundary — keyword/string/error roles repaint immediately per preset |
| edge_unknown_theme_suggests_the_closest_preset_and_keeps_the_old_one | malformed_input — typo is rejected with a suggestion and old palette kept |
| edge_every_colour_preset_fills_all_paint_roles | duplicate_missing_keys — no missing or repeated role in any colour preset |
| edge_theme_suggestion_appears_only_for_near_misses | malformed_input — no wild guess for an unrelated name |

## Edge-case matrix
- empty — covered: empty/whitespace names are still rejected by the existing `edge_unknown_theme_is_an_error_naming_every_available_theme`; colour-off card emits no escapes.
- singleton — covered: each preset resolves and each role label has exactly one swatch.
- boundary — covered: switch updates keyword/string/error immediately; first and last presets in `Theme::ALL` are exercised by the listing tests.
- out_of_bounds — N/A: theme selection is name-based, not index-based; no user-facing index.
- type_mismatch — N/A: names are text; the only input type is `&str`.
- numeric_boundary — N/A: no numeric theme input.
- unicode — covered by existing theme tests (`日本語`, emoji/CJK text in `no_colour_theme_is_byte_identical_to_a_disabled_style`); the new suggestion test confirms unrelated Unicode gets no guess.
- nesting_recursion — N/A: palettes are flat role tables.
- duplicate_missing_keys — covered: `edge_every_colour_preset_fills_all_paint_roles`.
- malformed_input — covered: unknown/typo names produce an error with all names plus an optional suggestion.
- resource_limit — N/A: fixed nine-theme table, no runtime allocation beyond the output string.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 784 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-140" | PREFLIGHT CLEAN |

Full `cargo test --all-targets` was not re-run locally per the pipeline instruction; the dispatcher runs the full `verify.sh` suite after the phase.

## Invariants touched
- None of the language invariants (`.rb`, `end`, `set`, `say`, `Value`, `Error`) changed.
- `Theme::ALL` grew from 3 to 9 values and `:themes` sample rows gained colour blocks.
- Unknown-theme errors now append `Did you mean '<name>'?` when a shipped name is near; the full available-name list is unchanged.

## Known gaps / follow-ups
- None.
