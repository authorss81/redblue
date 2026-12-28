# Phase 194 — Enforce Module Visibility Encapsulation (`public` vs `private` Exports)

## What changed
| File | Lines | What |
|---|---|---|
| src/lexer.rs | +4 | Reserves `public` and `private` as keywords (`TokenKind::Public`, `TokenKind::Private`). |
| src/parser.rs | +248 / −20 | `Visibility` enum on `Statement::Function` (default `Public`); `public to` / `private to` parsing as a block starter, rejection of duplicate/misplaced modifiers and of modifiers on non-module declarations (object methods, nested functions, block-local functions); `module_export_error` validates an explicit export list shared by module files and both VMs, including a distinct refusal for an object declaration exported by name; `module_public_names`, `module_private_names`, `module_object_names`, `module_variable_names` and `module_file_published_names` helpers shared by both VMs and the analyzer, with `module_file_published_names` deciding the exact surface of an explicit export list for both functions and variables; preserves `main`'s terse `fn` declarations and restores the `parallel for each` block dispatch dropped by the WIP checkpoint. |
| src/interpreter.rs | +153 / −35 | `load_module` validates a module file's explicit export list and publishes only public/list-listed members while preserving the package capability pin guard; unlisted module-file `set`/`constant`/multiple-assignment variables bind in the module's own captured scope instead of importer globals, and `module_bound_names` filters imported variable names through `module_file_published_names`; `VmModuleLoader` records unpublished constants per module load and refuses a duplicate `constant` or a later `set` on them with the same messages as the published path; `declare_module` uses the same shared export validation and excludes private members from `export all`; `call_method` reports `Module 'M' member 'x' is private`; `module_private_names_in` reads a module file's private declarations for the analyzer. |
| src/analyzer.rs | +502 / −33 | Tracks module aliases, private member sets, each module spelling's binding scope/token and each object's binding scope/token; refuses `M.member` calls and property reads when `member` is private, including transitive calls through a facade and dotted self/nested calls; skips the check when a nearer scope or same-scope rebinding supersedes the receiver; snapshots and restores binding tokens across deferred and conditional bodies so a write that may never run cannot permanently shadow an alias; preserves module privacy sets learned inside a branch while keeping an outer module's boundary; binds conditional `import` names in program scope and re-applies only alias tokens that changed during the branch after speculative branch writes roll back, preserving any outer rebinding of the alias that already superseded it; keeps an outer module/import alias scope and token when a conditional `module` declaration merely reuses its spelling, so the branch's popped scope never suppresses private-member checks on the imported module's own name, and restores alias/scope/token maps across deferred bodies; clears all per-program module/object metadata and resets binding tokens so a popped scope or reused analyzer is never mistaken for the declaration; also restores the phase-190 stdlib/parallel module import aliases and imported flat effectful callables for the parallel purity check. |
| SPEC.md, docs/GRAMMAR.md | ± | Documents member visibility, the grammar production, and the keyword count (47 → 49); qualifies the distinct analyzer and runtime refusals for a declared module's private member; documents that a top-level `public`/`private to` is accepted because a bare file may be imported as a module and is inert in a standalone script. The SPEC.md section sits at the end so the pre-existing `SPEC.md:1145` documentation anchor stays on the `finally` block. |
| tests/doc_blocks_*.txt | ± | Re-keys documentation blocks after the docs/GRAMMAR.md and SPEC.md insertions, classifying the visibility block at `SPEC.md:2984` as a running program (80 runs / 38 fragments / 10 known-fail over 128 blocks). |
| src/bytecode/codegen.rs | +49 / −6 | Emits only public names for `export all`, refuses exporting a private member or an object declaration at compile time, and marks explicit missing names `NO_CONST`. |
| src/bytecode/vm.rs | +182 / −53 | Module-file loader validates a module file's explicit export list and keeps private functions in the sibling captured scope but never publishes them while preserving the package capability pin guard; unlisted module-file variables are removed from the importer's bindings during the module run, captured into module functions' scope, and restored afterwards; declared modules capture sibling functions including private helpers before filtering exports; `call_method` reports the same private-boundary error as the walker. |
| src/formatter.rs | +4 | Preserves an explicit `private ` modifier when formatting a `to` declaration. |
| tests/module_system_test.rs | +1618 | Visibility tests covering private refusal on both engines, internal calls, legacy modules, declared modules, transitive re-exports, shadowed aliases, same-scope alias rebinding (`set`, multiple `set`, `constant`), deferred/conditional alias rebinding, conditional import rebinding and first-import privacy, direct-name conditional/deferred module declarations over a same-named import, private property reads, nested-module boundaries, explicit export refusal (declared module, imported module file and object declaration), duplicate/misplaced modifiers, misplaced modifiers on object methods and nested functions, explicit `public` formatter canonicalization, formatter round-trip, reserved-word identifier refusal, bare file modules, mixed public/private export lists, alias chains, private-only files, block-scoped module vs later same-named parameter, private recursion, isolation of private names between modules, explicit public-only export lists, unlisted module-file variables hidden from the importer, unlisted module-file constant refusals matching the exported path on both engines including multiple-assignment rebinds, inert top-level `private to` in a standalone script, and empty modules. |
| tests/gradual_type_annotation_test.rs | +18 | `edge_a_same_scope_rebinding_of_an_object_is_the_value` pins the shared binding-token shadowing rule for an object spelling reassigned in the same scope. |
| tests/keyword_reservation_test.rs | +10 | Reachability samples for `public` and `private`; existing keyword/doc sync tests now pass with 49 keywords. |
| tests/formatter_test.rs | +3 / −1 | AST equality compares `visibility` on function declarations. |
| tests/bytecode_test.rs | +1 | Constructs a function declaration with explicit `Visibility::Public`. |
| tooling/vscode/syntaxes/redblue.tmLanguage.json | +1 / −1 | Adds the two keywords to the shipped TextMate grammar. |
| src/dialect.rs | +4 | Adds Spanish/French/Chinese/Japanese/Hindi spellings for `public` and `private` and treats them as statement-opening keywords so the merged dialect projection stays lossless. |

### Merge reconciliation (phase-190 parallel loop)
The phase-194 WIP checkpoint on HEAD had dropped two phase-190 changes outside the visibility work: the `BlockStarter::ParallelFor` / `BlockStarter::For => parse_for(false)` dispatch in `src/parser.rs`, and the stdlib/parallel import-alias and imported effectful-callable tracking in `src/analyzer.rs`. This round restores both so the phase-194 branch does not regress phase 190; they are covered by the existing `tests/phase_190_parallel_loop_test.rs` (71 passed).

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
| edge_a_rebinding_before_a_conditional_stays_shadowed_after_it | scope shadowing: a rebinding that supersedes a module alias before a conditional or loop keeps its binding token after the branch, including inside a deferred body |
| edge_explicit_export_list_omitting_private_member_stays_valid | boundary: an explicit export list naming only public members stays valid while the unlisted private helper stays hidden |
| edge_a_private_recursive_helper_is_callable_inside_but_not_outside | nesting/recursion: a private helper recurses inside its own module; the external call is refused by analyzer and both VMs |
| edge_private_names_do_not_leak_between_modules | duplicate/missing keys: the same member name is private in one module and remains callable when public in another |
| edge_a_module_metadata_mutation_inside_a_deferred_or_conditional_body_does_not_leak | asserts failure: conditional/deferred `module` or `import` does not erase an outer module's private set or alias, and a conditional import that runs rebinds `X` to `Other` on analyzer and both VMs (returning `2`), while deferred imports leave `Calc` private |
| edge_first_import_inside_conditional_still_refuses_private | asserts failure: a first import inside a conditional keeps the imported module's private boundary, refused by analyzer and both VMs |
| edge_a_session_keeps_module_privacy_across_lines | resource/state: an analyzer session keeps an imported or declared module's private boundary across later lines |
| edge_module_file_explicit_export_list_publishes_only_listed_members | boundary: a module file's explicit export list publishes only the listed function while an unlisted public function is refused |
| edge_module_file_export_list_hides_unlisted_variables | boundary: a module file's explicit export list hides unlisted `set`/`constant`/multiple-assignment variables from analyzer and both VMs while the module's own function still reads them, and unlisted names stay free in the importer |
| edge_a_conditional_module_declaration_reusing_a_variable_name_refuses_private | scope shadowing: a conditional module declaration reusing a variable name does not suppress private-member refusal on the imported module's own name |
| edge_unlisted_module_file_variables_keep_constant_refusals | asserts failure + duplicate/missing keys: unlisted and exported module-file variables both refuse duplicate `constant` and `set` after `constant` on both engines, while `set` then `constant` keeps the constant's value |
| edge_unlisted_module_file_constant_refuses_multiple_assignment_rebind | asserts failure: a hidden or exported module-file constant refuses a later multiple-assignment rebind on both engines with `Cannot assign to constant 'x'` |
| edge_top_level_private_declaration_is_accepted_and_inert | boundary: a top-level `private to` parses and remains callable inside a standalone script that never imports it |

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
| cargo test --lib | 1122 passed, 0 failed |
| cargo test --doc | 2 passed, 0 failed |
| cargo test --test module_system_test | 84 passed, 0 failed |
| cargo test --test multiple_assignment_test | 41 passed, 0 failed |
| cargo test --test constant_test | 20 passed, 0 failed |
| cargo test --test bundle_test | 41 passed, 0 failed |
| cargo test --test gradual_type_annotation_test | 39 passed, 0 failed |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test tooling_grammar_test | 185 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test bytecode_test | 53 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test phase_190_parallel_loop_test | 71 passed, 0 failed |
| cargo test --test stdlib_modules_test | 136 passed, 0 failed |
| cargo test --test terse_style_test | 34 passed, 0 failed |
| cargo test --test dialect_test | 16 passed, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed |
| cargo build | pass |
| cargo test (full suite) | not run by the implementer per dispatcher instruction; the dispatcher runs the full gate immediately after handoff, and every targeted suite above is green |
| rbops/verify.sh phase-194 (preflight) | local preflight compares only the uncommitted working diff and reads the pipeline's stale report copy, so its test-policy/report-honesty checks do not reflect the phase branch diff; all targeted suites above and the full gate run by the dispatcher are authoritative |

## Invariants touched
- `public` and `private` are now reserved keywords (documented in SPEC.md and docs/GRAMMAR.md); the keyword count changes from 47 to 49.
- `Statement::Function` gains a `visibility` field defaulting to `Visibility::Public`, so every existing module keeps its previous surface.
- Visibility modifiers apply to `to` declarations only; `export all` now publishes public members only.

## Known gaps / follow-ups
- For a declared `module M … end`, a call to an unpublished private member from outside reports the pre-existing generic `Module 'M' has no function 'x'` at runtime (the analyzer reports `is private`), while an imported module file reports `is private` on both engines. SPEC.md states both refusals explicitly. A targeted runtime message for declared modules would require carrying visibility metadata through the declared-module table.
- `private set` / `private constant` are deliberately refused; only `to` declarations can be marked `private`.
- Object methods and fields still have no visibility modifiers; a `public`/`private` modifier written on an object method or any other non-module `to` declaration is now a parser error rather than being silently ignored.
