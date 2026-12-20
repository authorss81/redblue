# Phase 173 — Audit & Harden Text Slicing, Collection Semantics & JSON Object Parsing

> Scope note: the manifest in `../rbops/phases.json` titles this phase
> "Audit & Harden Unicode Grapheme, Text Slicing & Collection Semantics", while
> the source-level fix below is JSON object-member parsing. The mismatch is
> recorded in `phases/phase-173/FINDINGS.md`; extended grapheme segmentation
> remains Phase 175.

## Reproduced finding
`json.parse` split each object member at the first `:` with `splitn(2, ':')`,
including a colon inside a quoted key. A valid JSON document whose key contains
a colon was refused as `Invalid JSON string` on both engines. The smallest
command that showed it:

```
$ ./target/debug/rb run target/tmp/colon_key.rbl
Error: RuntimeError: RuntimeError: Invalid JSON string
  --> 1:1
  --> 1:1
```

where `target/tmp/colon_key.rbl` was:

```redblue
set r to json.parse("{\"a:b\": 1, \"x\": 2}")
say r
```

`rb vm` printed the same `Invalid JSON string` refusal. The other audited
surfaces — scalar Unicode slicing (`😀`, RTL, combining marks, CJK, ZWJ family),
list negative/out-of-bounds errors, empty collection equality, deterministic
`keys`/`values` order, and copy-on-write derived lists — already behaved
identically on both engines and are now pinned by differential tests.

## What changed
| File | Lines | What |
|---|---|---|
| src/runtime.rs | +75 −29 | Added `scan_json_string`, one shared scanner for the end of a quoted JSON string (both splitters now use it through `next_json_structural`), so escape rules cannot drift between `split_json_pairs` and `split_json_pair`. `split_json_pair` splits an object member at the first colon *outside* a quoted key; `parse_json_object` uses it instead of `splitn(2, ':')`, so keys such as `"a:b"` and nested values such as `{"k:q": [2, 3]}` parse on both engines and round-trip through `json.stringify` with their field order intact. |
| tests/phase_173_unicode_collections_test.rs | +342 | Added eight differential tests covering colon-containing JSON keys with escaped quotes/backslashes, malformed members with no outside-string colon, unterminated quoted strings, Unicode scalar slicing parity (emoji/RTL/combining/CJK/ZWJ), list negative and out-of-bounds named errors, mutated slice copies against their sources, and structural empty-collection equality. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_json_keys_with_colons_round_trip_on_both_engines | duplicate_missing_keys, boundary, unicode: keys `"a:b"` and nested `"k:q"` parse, `keys`/`values` preserve order, and `json.stringify` round-trips the colon key (previously refused as `Invalid JSON string`) |
| edge_json_pair_scanner_respects_escaped_quotes_and_backslashes | unicode, boundary: keys containing an escaped quote before a colon (`"a\"b:c"`) and a literal backslash before a colon (`"a\\:b"`) parse, preserve `keys` order, and round-trip through `json.stringify` on both engines |
| edge_json_member_without_outside_colon_is_refused | malformed_input: a member with no colon outside its quoted key (`{"a"}`, `{"a:b"}`, and `{"a": 1, "b"}`) is refused with `Invalid JSON object` on both engines instead of being silently dropped |
| edge_json_unterminated_string_is_refused | malformed_input, empty/boundary: a key whose closing quote is escaped and a value with no closing quote both hit `scan_json_string`'s `None` path and are refused with `Invalid JSON object` / `Invalid JSON string` on both engines |
| edge_unicode_slice_parity_emoji_rtl_combining_cjk_and_zwj | unicode, singleton, boundary: emoji, Arabic RTL, CJK, `e` + U+0301 combining mark, and the 7-scalar ZWJ family `👨‍👩‍👧‍👦` slice identically as Unicode scalars on `rb run` and `rb vm`; `length`, `index_of`, `last_index_of`, and `count` agree on the ZWJ sequence and its boundaries |
| edge_list_negative_and_out_of_bounds_errors_agree | out_of_bounds, type_mismatch, numeric_boundary: singleton/empty lists, index `-1` and `-len` valid, `-len-1`/`len` refused with the named `RuntimeError`, fractional `±0.5`, huge `±1e300`, non-number index, and indexing a non-list all give the same named message on both engines |
| edge_mutated_slice_copies_do_not_alias_sources | singleton, boundary, nesting_recursion: `take`, `skip`, `reverse`, `sort`, `push`, `map`, `filter`, `chain`, `enumerate`, same-length `take`, inline two-item and heap three-item lists, nested list rows, record fields, and `keys` copies stay isolated after `append`/`set` mutation; nested record elements copy on mutation |
| edge_empty_collection_equality_is_structural | empty, duplicate_missing_keys: `[] == []`, `{} == {}`, `[] != {}`, nested empties, record field order equality, `keys({}) == []`, empty deques, counters, defaultdicts, and popped-to-empty deque equality all match structurally on both engines |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 879 passed, 0 failed, 0 ignored (re-run on the current tree after the scanner refactor) |
| cargo test --test phase_173_unicode_collections_test | 8 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_modules_test --test record_order_test --test data_formats_test --test phase_173_unicode_collections_test | 189 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-173 | pass (PREFLIGHT CLEAN — diff checks only) |
| ./rbops/verify.sh phase-173 | full gate not run locally by policy: dispatcher runs build, all-targets tests and doc tests after this worker exits; preflight row above is clean |

## Edge-case matrix
- empty — covered: `[] == []`, `{} == {}`, empty deque/counter/defaultdict equality, empty-list indexing, `text.slice("", 0, 0)`, and empty ZWJ-free boundaries already covered by existing suites.
- singleton — covered: `[7][-1]`, one-element record/list mutation isolation, singleton `text.slice`, and all collection copies tested on one- and two-item inline lists.
- boundary — covered: index `0`, `len-1`, `len`, `-len`, inline capacity 2 versus heap capacity 3, and ZWJ scalar boundaries `0`, `7`, full length.
- out_of_bounds — covered: `[]`, `[1]` at `1`/`-2`, `[1,2]` at `1e300`/`-1e300`, fractional and non-number indexes all give named `RuntimeError`s on both engines.
- type_mismatch — covered: `xs["0"]` gives `Index must be a number`, `5[0]` gives `Cannot index non-list`, and both are asserted identically on both engines.
- numeric_boundary — covered: `-0.5`, `1e300`, `-1e300`, and list bounds arithmetic at extremes; text slice numeric limits remain pinned by `tests/text_slicing_search_test.rs`.
- unicode — covered: emoji, Arabic RTL, combining mark U+0301, CJK, and ZWJ family sequence slicing/search/length parity; colon-containing JSON keys (including escaped quotes and backslashes) round-trip.
- nesting_recursion — covered: nested lists of records/lists are copied rather than aliased when mutated; deeply nested ZWJ family slicing stays flat scalar traversal.
- duplicate_missing_keys — covered: colon-key JSON object parsing and `keys`/`values` order; existing duplicate JSON-key tests (last value wins, first position kept) still pass.
- malformed_input — covered: existing malformed JSON/CSV/TOML tests still pass; `edge_json_member_without_outside_colon_is_refused` asserts on both engines that `split_json_pair` returning `None` for a member with no outside-string colon (`{"a"}`, `{"a:b"}`, `{"a": 1, "b"}`) produces `Invalid JSON object` instead of dropping the field; `edge_json_unterminated_string_is_refused` pins the shared scanner's unterminated-string `None` path for both a key and a value.
- resource_limit — N/A: the change scans one object member in linear time and adds no new allocation or recursion path; existing JSON depth limit is unchanged.

## Invariants touched
- None: list values remain copy-on-write, text indices remain Unicode scalar
  values (grapheme segmentation is Phase 175), and only valid JSON keys
  containing colons changed from a refusal to the specified parsed key.

## Known gaps / follow-ups
- Unicode text indexing is still scalar-based rather than extended grapheme
  cluster based; the ZWJ family test pins scalar behavior for Phase 173 and
  Phase 175 owns grapheme clusters.
- Bytecode VM runtime errors still report column 1 because `.rbc`
  instructions carry line only; `tests/differential_test.rs` documents this
  existing convention, and the new tests compare named error messages rather
  than source columns.
