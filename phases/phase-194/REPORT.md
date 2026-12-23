# Phase 194 — Enforce Module Visibility Encapsulation (`public` vs `private` Exports)

## What changed
| File | Lines | What |
|---|---|---|
| src/lexer.rs | +4 | Reserves `public` and `private` as keywords (`TokenKind::Public`, `TokenKind::Private`). |
| src/parser.rs | +205 / −19 | `Visibility` enum on `Statement::Function` (default `Public`); `public to` / `private to` parsing as a block starter, rejection of duplicate/misplaced modifiers and of modifiers on non-module declarations (object methods, nested functions, block-local functions); `module_export_error` validates an explicit export list shared by module files and both VMs, including a distinct refusal for an object declaration exported by name; `module_public_names`, `module_private_names` and `module_object_names` helpers shared by both VMs and the analyzer; preserves `main`'s terse `fn` declarations. |
| src/interpreter.rs | +69 / −36 | `load_module` validates a module file's explicit export list and publishes only public members; `declare_module` uses the same shared export validation and excludes private members from `export all`; `call_method` reports `Module 'M' member 'x' is private`; `module_private_names_in` reads a module file's private declarations for the analyzer. |
| src/analyzer.rs | +224 / −70 | Tracks module aliases, private member sets, each module spelling's binding scope/token and each object's binding scope/token; refuses `M.member` calls and property reads when `member` is private, including transitive calls through a facade and dotted self/nested calls; skips the check when a nearer scope or same-scope rebinding supersedes the receiver; snapshots and restores binding tokens across deferred and conditional bodies so a write that may never run cannot permanently shadow an alias; clears all per-program module/object metadata and resets binding tokens so a popped scope or reused analyzer is never mistaken for the declaration. |
| SPEC.md, docs/GRAMMAR.md | ± | Documents member visibility, the grammar production, and the keyword count (47 → 49); qualifies the distinct analyzer and runtime refusals for a declared module's private member. The SPEC.md section sits at the end so the pre-existing `SPEC.md:1145` documentation anchor stays on the `finally` block. |
| tests/doc_blocks_*.txt | ± | Re-keys documentation blocks after the docs/GRAMMAR.md and SPEC.md insertions from both branches, classifying the visibility block at merged `SPEC.md:2907` as a running program (79 runs / 38 fragments / 10 known-fail over 127 blocks). |
| src/bytecode/codegen.rs | +49 / −6 | Emits only public names for `export all`, refuses exporting a private member or an object declaration at compile time, and marks explicit missing names `NO_CONST`. |
| src/bytecode/vm.rs | +104 / −53 | Module-file loader validates a module file's explicit export list, keeps private functions in the sibling captured scope but never publishes them; declared modules capture sibling functions including private helpers before filtering exports; `call_method` reports the same private-boundary error as the walker. |
| src/formatter.rs | +4 | Preserves an explicit `private ` modifier when formatting a `to` declaration. |
| tests/module_system_test.rs | +1210 | Visibility tests covering private refusal on both engines, internal calls, legacy modules, declared modules, transitive re-exports, shadowed aliases, same-scope alias rebinding (`set`, multiple `set`, `constant`), deferred/conditional alias rebinding, private property reads, nested-module boundaries, explicit export refusal (declared module, imported module file and object declaration), duplicate/misplaced modifiers, misplaced modifiers on object methods and nested functions, explicit `public` formatter canonicalization, formatter round-trip, reserved-word identifier refusal, bare file modules, mixed public/private export lists, alias chains, private-only files, block-scoped module vs later same-named parameter, and empty modules. |
| tests/gradual_type_annotation_test.rs | +18 | `edge_a_same_scope_rebinding_of_an_object_is_the_value` pins the shared binding-token shadowing rule for an object spelling reassigned in the same scope. |
| tests/unreviewed_work_ack_test.rs | +1 | Acknowledges the unrelated ops-tooling commit `43f0ee852fb6d9287b4038c22aad43273f698ce8` (`scripts/sync_ecosystem_repos.py`, outside `src/`) whose subject matches the checkpoint selector; needed so the unreviewed-work audit accepts this tree without rewriting published history. |
| tests/keyword_reservation_test.rs | +10 | Reachability samples for `public` and `private`; existing keyword/doc sync tests now pass with 49 keywords. |
| tests/formatter_test.rs | +3 / −1 | AST equality compares `visibility` on function declarations. |
| tests/bytecode_test.rs | +1 | Constructs a function declaration with explicit `Visibility::Public`. |
| tooling/vscode/syntaxes/redblue.tmLanguage.json | +1 / −1 | Adds the two keywords to the shipped TextMate grammar. |
| src/dialect.rs | +4 | Adds Spanish/French/Chinese/Japanese/Hindi spellings for `public` and `private` and treats them as statement-opening keywords so the merged dialect projection stays lossless. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_private_module_helper_is_refused_from_outside | asserts failure: analyzer and both VMs refuse `C.hidden_helper(1)` with `is private` |
| edge_a_module_reaches_its_own_private_helper | singleton/boundary: public wrapper calls its private helper; mangled `Calc_helper` name is unbound |
| edge_legacy_module_without_modifiers_stays_public | backward compatibility: legacy wrapped and bare file modules unchanged |
| edge_declared_module_private_is_hidden_from_export_all | duplicate/missing surface: `export all` excludes private, public reaches private internally, external call refused |
| edge_transitive_reexport_does_not_leak_a_private_helper | nesting/transitive: facade reaches inner public member, never inner private helper or its own private wrapper |
| edge_exporting_a_private_declaration_is_refused | asserts failure: runtime and bytecode compiler both refuse `export hidden` |
| edge_duplicate_and_misplaced_visibility_modifiers_are_parser_errors | malformed input: duplicate modifiers and modifiers on `set`/`constant`/stray word are parser errors |
| edge_private_modifier_survives_formatting | determinism: formatter preserves `private`, is idempotent, and formatted module still refuses external calls |
| edge_public_marker_publishes_the_declaration | boundary: explicit `public` published while sibling private helper stays hidden |
| edge_a_shadowed_module_alias_is_the_local_not_the_module | scope shadowing: a local spelling an imported alias reaches its own member and the analyzer accepts it |
| edge_a_nested_module_cannot_reach_the_enclosing_modules_private_member | nesting/boundary: nested module and dotted self-call are refused by analyzer and both VMs |
| edge_visibility_keywords_are_reserved_from_identifier_positions | asserts failure: `public` and `private` cannot name a variable or declaration |
| edge_bare_module_file_honors_private_modifier | boundary: a bare module file hides its private helper while keeping internal calls |
| edge_export_list_mixing_public_and_private_refuses_the_private_name | asserts failure: an explicit export list naming a private member is refused |
| edge_private_only_bare_module_hides_its_only_member | asserts failure: a bare module whose only declaration is private publishes nothing |
| edge_private_member_is_refused_through_every_alias | duplicate/missing surface: a second import alias cannot reach a private member |
| edge_empty_visibility_module_exports_no_members | empty: an empty declared module refuses a member call cleanly on both engines |
| edge_module_file_export_list_naming_private_is_refused | asserts failure: an imported module file's export list naming a private helper is refused on both engines |
| edge_a_module_in_a_block_does_not_shadow_a_later_same_named_parameter | scope shadowing: a module declared in a block does not make a later sibling parameter look like that module |
| edge_visibility_modifier_outside_a_module_is_refused | malformed input: `public`/`private` on object methods, nested functions and block-local functions are parser errors |
| edge_module_metadata_does_not_leak_between_programs | resource/state: a reused analyzer clears per-program module private/alias/scope metadata between programs |
| edge_a_same_scope_rebinding_of_a_module_alias_is_the_value | scope shadowing: same-scope `set`, multiple `set` and `constant` supersede the module alias; unshadowed module still refuses |
| edge_property_access_to_a_private_module_member_is_refused | asserts failure: bare property read of a private member is refused by analyzer and both VMs; public member remains readable |
| edge_a_same_scope_rebinding_of_an_object_is_the_value | scope shadowing: same-scope reassignment of an object name is the value, not the object receiver |
| edge_explicit_public_modifier_formats_to_the_default | determinism: `public to` canonicalizes to `to` and reformats identically |
| edge_module_file_export_list_naming_an_object_is_refused | asserts failure: an object export is refused with a non-exportable message on both engines and the compiler, not a false "does not define" |
| edge_a_rebinding_inside_a_deferred_or_conditional_body_does_not_shadow_the_alias | scope shadowing: a write in a deferred/conditional body does not suppress the private check after the body, while still shadowing inside it |

## Test matrix
| Row | Status |
|---|---|
| empty | N/A — no collection-valued API added; a stray bare modifier is refused under malformed input |
| singleton | covered — a single public/private declaration each publish or hide exactly its own member |
| boundary | covered — explicit `public` equals the default; `export all` boundary excludes only private members |
| out_of_bounds | N/A — no indexing or indexing-adjacent behaviour changed |
| type_mismatch | N/A — visibility is syntactic; receiver/member shape is still checked by existing module rules |
| numeric_boundary | N/A — no numeric behaviour added or changed |
| unicode | N/A — new keywords are ASCII and identifiers are unaffected |
| nesting_recursion | covered — transitive re-export through a facade module does not leak a private helper |
| duplicate_missing_keys | covered — duplicate visibility modifiers rejected; exporting a private/missing member refused |
| malformed_input | covered — `public private to`, `private set`, `public constant`, and stray `private` are parser errors |
| resource_limit | N/A — visibility filtering is bounded by declaration lists already present; no new runtime resource |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (fast suites, run by verify.sh) | 4593 passed, 0 failed |
| cargo test --lib | 999 passed, 0 failed |
| cargo test --test module_system_test | 72 passed, 0 failed |
| cargo test --test gradual_type_annotation_test | 39 passed, 0 failed |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test tooling_grammar_test | 185 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test bytecode_test | 53 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test terse_style_test | 34 passed, 0 failed |
| cargo test --test dialect_test | 16 passed, 0 failed |
| rbops/verify.sh phase-194 (preflight) | pass — preflight clean; 13 rust / 0 redblue, 13 edge, 12 failure-asserting tests; 0 diff-based findings |

## Invariants touched
- `public` and `private` are now reserved keywords (documented in SPEC.md and docs/GRAMMAR.md); the keyword count changes from 47 to 49.
- `Statement::Function` gains a `visibility` field defaulting to `Visibility::Public`, so every existing module keeps its previous surface.
- Visibility modifiers apply to `to` declarations only; `export all` now publishes public members only.

## Known gaps / follow-ups
- For a declared `module M … end`, a call to an unpublished private member from outside reports the pre-existing generic `Module 'M' has no function 'x'` at runtime (the analyzer reports `is private`), while an imported module file reports `is private` on both engines. SPEC.md states both refusals explicitly. A targeted runtime message for declared modules would require carrying visibility metadata through the declared-module table.
- `private set` / `private constant` are deliberately refused; only `to` declarations can be marked `private`.
- Object methods and fields still have no visibility modifiers; a `public`/`private` modifier written on an object method or any other non-module `to` declaration is now a parser error rather than being silently ignored.
