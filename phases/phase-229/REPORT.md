# Phase 229 — Add generic function, object, and enum definitions with monomorphization

## What changed
| File | Lines | What |
|---|---|---|
| src/parser.rs | +871 −175 | Added `TypeExpr::Parameter`/substitution/parameter detection and `TypeExpr::specialize_name`; generic type-parameter parsing on functions, async functions, methods, objects and enums in both `of T` and `<T>` spellings; `Expr::TypeApplication`, `type_args` on calls/method calls, generic suffix lookahead, and parsed `enum` declarations with payload variants. |
| src/analyzer.rs | +408 −21 | Tracks generic object/enum declarations and per-signature type parameters; substitutes type arguments when inferring generic call results; checks explicit type-argument arity and concrete argument types for generic functions/methods/type applications with spanned diagnostics naming the declared parameters; checks value-argument arity (too few/too many) on the generic instantiation path; reports generic argument mismatches at the call span with the parameter declaration as a secondary note; names generic enums as enums in arity diagnostics; rejects explicit method type arguments on receivers whose declaring type is not statically named or that declare no such method, documenting that restriction; validates lowered enum constructors with the declaration span. |
| src/bytecode/codegen.rs | +1278 −214 | Builds a deterministic fixed-point `GenericPlan` of generic declarations and concrete instantiations with a bounded `MAX_GENERIC_SPECIALIZATIONS = 128` budget; keys method declarations and specializations by declaring object so objects with same-named generic methods emit only their own blocks, resolves receiver calls through the `extends` ancestry and walks every `when` arm when collecting generic declarations; records each instantiation's span so budget errors point at the call that crossed the limit; emits mangled specialized function/async-function/method/object/enum blocks (`identity$number`, `Box$list_of_number`, `Pair$number$text`, `Option$number`); substitutes active type parameters while compiling specialization bodies; resolves generic calls, methods, receivers and spawned generic calls to specialized names. |
| src/interpreter.rs | +26 −4 | Evaluates `TypeApplication` dynamically to its base object/type, resolves method receivers of the form `TypeApplication`, and declares enums as object-shaped values using the shared lowering. |
| src/runtime.rs | +142 −12 | Shares `enum_object_body` lowering for variant construction and binds `variant`/`value`/`values` payload records for both engines; threads the enum declaration span into every synthesized statement and variable expression. |
| src/formatter.rs | +86 −7 | Formats generic declaration signatures, explicit call type arguments, generic receiver type applications, and enum declarations. |
| src/doc.rs | +39 −3 | Documents generic object/enum headers, enum variants with their payload types, and type parameters. |
| src/linter.rs | +9 −1 | Traverses `TypeApplication` bases and generic declarations for unused-name analysis. |
| src/repl/introspect.rs | +6 −2 | Traverses generic type application expressions when collecting Repl calls/references. |
| src/repl/weight.rs | +12 −1 | Traverses `TypeApplication` expressions when estimating value size. |
| src/bytecode/typed_ir.rs | +5 −2 | Lowers `TypeApplication` through its base expression in the typed IR. |
| tests/generic_declaration_test.rs | +1257 −2 | 30 tests for generic functions, objects, enums, methods, nested instantiations, collision-safe mangling, owner-scoped method monomorphization, monomorphized blocks, numeric fast path, analyzer diagnostics (including unresolved receivers and dynamic generic arity), malformed declarations, runtime parity, instantiation-spanned recursion budget, async generics, and spawned generics. |
| tests/doc_test.rs | +31 −0 | Documents enum variant payload types alongside their declarations. |
| tests/bytecode_test.rs | +1 −0 | Updates a manually constructed `Statement::Function` for the new `type_params` field. |
| tests/formatter_test.rs | +24 −5 | Compares generic AST fields/type arguments in the formatter round-trip tests. |
| tests/index_words_test.rs | +2 −2 | Updates `Expr::Call` pattern matches for explicit `type_args`. |

## Tests added
| Test | Edge class covered |
|---|---|
| `generic_functions_monomorphize_to_distinct_typed_blocks` | singleton/boundary: distinct `identity$number`/`identity$text` blocks and both-engine parity |
| `numeric_generic_specialization_uses_numeric_fast_path` | numeric boundary: numeric generic specialization keeps VM numeric fast-path hits > 0 |
| `nested_generic_instantiation_box_of_list_of_number` | nesting_recursion: `Box<list of number>` specialization and element access on both engines |
| `generic_enums_execute_identically_on_both_engines` | singleton/boundary: generic enum payload construction and unit variant parity |
| `generic_methods_and_english_of_spelling_match_across_engines` | generic methods + English `of T` spelling for declarations, calls and type receivers |
| `edge_generic_instantiations_handle_empty_unicode_and_boundaries` | empty, singleton, boundary, unicode: empty text/list, single-element list, `"héllo 😀"`, zero |
| `dynamic_unannotated_generic_calls_preserve_parity` | dynamic unannotated generic calls, object/enum base declarations |
| `analyzer_rejects_wrong_type_arity_naming_parameter` | type_mismatch/failure: wrong type-arg count reports declared parameter `'T'` and counts with call span |
| `analyzer_rejects_mismatched_concrete_argument_naming_parameter` | type_mismatch/failure: concrete mismatches for function, object constructor and enum payload name `'T'` with spans |
| `edge_generic_type_application_arity_and_nested_mismatch_are_rejected` | type_mismatch/boundary/failure: nested list substitution and type-application arity diagnostics naming `'T'` |
| `generic_multi_parameter_objects_and_english_of_spelling` | boundary: multi-parameter `Pair$number$text` and English enum specialization parity |
| `analyzer_rejects_generic_method_arity_and_mismatch` | type_mismatch/failure: method arity/mismatch naming `'U'`, and non-generic explicit type args refused |
| `edge_malformed_generic_declarations_are_rejected` | malformed_input/duplicate_missing_keys/failure: duplicate type parameters in both spellings and empty `<>` rejected with spans |
| `edge_nested_generic_calls_and_recursion_preserve_parity` | nesting_recursion: nested generic calls and recursive countdown preserve parity and specialize |
| `generic_object_and_method_specializations_run_on_both_engines` | object/method specialization blocks and explicit generic method calls |
| `edge_generic_numeric_boundaries_preserve_parity` | numeric_boundary: `-0.0`, `0.1`, `2^53`, `1e308` parity and precision |
| `edge_generic_runtime_failures_match_across_engines` | out_of_bounds/duplicate_missing_keys/failure: out-of-bounds list read and missing enum variant/property produce matching runtime errors |
| `edge_recursive_growing_generic_monomorphization_is_bounded` | resource_limit/nesting_recursion/failure: unbounded growing recursion stops at budget with spanned compile error naming the cause |
| `generic_async_function_specialization_runs_on_both_engines` | async generic declarations emit `relay$number`/`relay$text` and run identically |
| `generic_spawned_function_specializes_on_both_engines` | spawned generic function calls resolve specialized blocks and await identically |
| `edge_type_vocabulary_variables_stay_comparisons_before_generic_suffix` | comparison chains using type-vocabulary variables (`a < number > (d)`) stay comparisons, not generic calls |
| `edge_multiple_enums_keep_their_own_bindings` | duplicate_missing_keys: multiple enum declarations analyze and run with distinct names |
| `edge_colliding_generic_type_arguments_get_distinct_specializations` | nesting_recursion: `list of a<number>` and `list_of_a<number>` emit distinct mangled `Box$…` specializations |
| `doc_renders_enum_variant_payload_types` | documentation renders `Some of T` and multi-type variant payloads |
| `edge_explicit_method_type_args_on_unresolved_receiver_are_rejected` | type_mismatch/failure: explicit method type arguments on an instance receiver are refused at analysis with the method name, the declaring-type restriction and call span |
| `edge_generic_value_argument_arity_is_checked_on_every_path` | type_mismatch/failure/boundary: too-few and too-many value arguments are rejected on generic functions, generic methods and generic object/enum type applications, naming the declaration and both counts |
| `edge_enum_payload_mismatch_uses_call_span_and_enum_arity_names_enum` | failure/duplicate_missing_keys: enum payload mismatches point at the call line with the declaration as a secondary note, and generic enum arity errors name `enum` rather than `object` |
| `edge_generic_method_specializations_stay_on_declaring_object` | duplicate_missing_keys/boundary: two objects declaring the same-named generic method emit the specialization block only on the declaring object |
| `edge_inherited_generic_method_across_extends_preserves_parity` | nesting_recursion/boundary: generic method inherited through `extends` resolves to the declaring parent, emits one specialization, and runs on both engines |
| `edge_generic_declaration_inside_when_branches_preserves_parity` | nesting_recursion/boundary: generic functions declared inside `when` arms and the `otherwise` branch are planned, specialized, and run on both engines |
| `edge_monomorphization_budget_points_at_instantiation_not_first_declaration` | resource_limit/failure: budget error is `Error::Analyzer` and points at the recursive instantiation line, not the first generic declaration |
| `edge_enum_lowering_threads_declaration_span_into_generated_nodes` | boundary: every synthesized enum statement and record variable carries the enum declaration span |

## Edge-case matrix
- empty — covered by `edge_generic_instantiations_handle_empty_unicode_and_boundaries` (`identity<text>("")`, `identity<list of number>([])`).
- singleton — covered by `edge_generic_instantiations_handle_empty_unicode_and_boundaries` (one-element list), `generic_functions_monomorphize_to_distinct_typed_blocks`, and `generic_enums_execute_identically_on_both_engines`.
- boundary — covered by empty/zero/single-list checks, multi-parameter specializations, and exact one-block-per-specialization assertions.
- out_of_bounds — covered by `edge_generic_runtime_failures_match_across_engines` (`box.value[9]` on a two-element specialized list, both engines agree on the error).
- type_mismatch — covered by the five analyzer rejection tests for arity and concrete argument mismatches across functions, objects, enums, methods and type applications, plus explicit type arguments on unresolved method receivers.
- numeric_boundary — covered by `edge_generic_numeric_boundaries_preserve_parity` (`-0.0`, `0.1`, `9007199254740992`, `1e308`) and the numeric fast-path test.
- unicode — covered by `edge_generic_instantiations_handle_empty_unicode_and_boundaries` (`"héllo 😀"`).
- nesting_recursion — covered by `nested_generic_instantiation_box_of_list_of_number`, `edge_nested_generic_calls_and_recursion_preserve_parity`, and the bounded recursive instantiation test.
- duplicate_missing_keys — covered by duplicate type-parameter refusal and missing enum variant/property runtime parity in `edge_malformed_generic_declarations_are_rejected` and `edge_generic_runtime_failures_match_across_engines`.
- malformed_input — covered by `edge_malformed_generic_declarations_are_rejected` (`<T, T>`, `of T and T`, `<>`) with spanned parser diagnostics.
- resource_limit — covered by `edge_recursive_growing_generic_monomorphization_is_bounded` and `edge_monomorphization_budget_points_at_instantiation_not_first_declaration`, asserting the 128-specialization budget turns unbounded recursive generics into a spanned `Error::Analyzer` pointing at the offending instantiation.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1168 passed, 0 failed |
| cargo test --test generic_declaration_test | 30 passed, 0 failed |
| cargo test --test doc_test | 21 passed, 0 failed |
| targeted integration suites (targeted tests listed below) | pass, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-229" | pass (PREFLIGHT CLEAN, exit 0) |

Targeted integration suites run: `bytecode_test` (53), `bytecode_vm_test` (86), `formatter_test` (77), `generic_declaration_test` (30), `generic_type_annotation_test` (31), `gradual_type_annotation_test` (39), `index_words_test` (37), `keyword_reservation_test` (50), `module_system_test` (84), `object_model_test` (39), `phase_211_async_test` (33), `phase_218_module_resolution_visibility_test` (66), `phase_220_typed_ssa_test` (30), `phase_226_module_resolution_edge_test` (20), `spec_conformance_test` (32), `type_annotation_test` (18), `typed_catch_test` (19), `bytecode_docs_test` (22), `closure_capture_test` (67), `contract_test` (38), `function_literal_test` (33), `phase_088_value_contract_test` (6), `phase_188_numeric_specialization_test` (16), `phase_227_loop_scope_overhead_test` (8), `repl_module_completion_test` (2), `terse_function_test` (10), `terse_style_test` (34).

## Invariants touched
- Generic declaration/call syntax (`of T`/`<T>` and `TypeApplication`) is added as the phase goal requires; `enum` declarations now parse, document, analyze and execute as object-shaped values with variant records (`variant`, `value`/`values`).
- No change to `Value` variants, `Error` variants, `.rb` extension, `say`, assignment, or `end` block syntax. `of` parameter annotations (`to f(x of number)`) remain refused by the grammar.

## Known gaps / follow-ups
- Monomorphization budget is a fixed 128 concrete specializations per program; larger legitimate programs could need a future configurable budget, but unbounded recursive instantiation is now guaranteed to fail cleanly with a spanned error.
- None otherwise.
