# Phase 166 — Add Gradual Type Annotations & Opt-In Static Type-Check Gate

## What changed

| File | Lines | What |
|---|---|---|
| src/parser.rs | +301 −8 | Parses optional `: <type>` annotations on `set`, `constant`, parameters, returns and `has` fields; `Program.annotations` carries them as erased metadata keyed by statement span; `TypeExpr` covers `number`, `text`, `yes/no`, `nothing`, `anything`, `list of <type>` and `A or B`; type nesting is bounded by the parser's 64-level guard and function-literal parameters still refuse annotations. |
| src/analyzer.rs | +360 −7 | Loads program annotations, infers shallow concrete/unknown types, and reports contradictory bindings, constants, fields, arguments and returns as spanned `Error::Analyzer` diagnostics with named declared/actual types; an unknown type or unannotated value stays silent (gradual compatibility). |
| src/formatter.rs | +48 −5 | Retains and renders annotation metadata for bindings, constants, parameters, returns and fields so `rb format` does not erase type checks. |
| SPEC.md | +29 −29 | Documents the implemented colon annotations and their gradual/optional/list vocabulary while keeping the still-refused `record of`/`object`/`function`/generic/`as` forms marked Not Implemented. |
| docs/GRAMMAR.md | +45 −48 | Updates §2.1, §4.1, §4.5 and §4.6 to describe the implemented annotated forms and keep Not Implemented notes only on the still-refused productions. |
| src/interpreter.rs, src/bytecode/vm.rs, src/testing/harness.rs | +6 −1 | Add the empty `annotations` field to existing `Program` construction sites; runtime bytecode/execution is unchanged for unannotated programs. |
| tests/gradual_type_annotation_test.rs | +964 | New suite covering annotated bindings/constants/parameters/returns/fields/methods, union and optional annotations, generic lists, gradual unknown coercion, dynamic-program parity, formatter preservation, malformed syntax and the deep-type resource bound. |
| tests/type_annotation_test.rs | +351 −433 | Rewritten as the implementation's contract test, as SPEC.md's own note requires when the annotation implementation lands: implemented forms now run/check, malformed and still-unimplemented forms remain refused, and the document markers are pinned. |
| tests/keyword_reservation_test.rs, tests/doc_blocks_*.txt | +49 −39 | Updates grammar-conformance samples and documentation-block line registries for the edited SPEC.md/GRAMMAR.md sections. |
| tests/bytecode_test.rs, tests/numeric_edge_test.rs | +8 −2 | Adds the empty `annotations` field to direct `Program` literals. |

The production change is the parser/analyzer pair above. `Program.annotations` is
erased static metadata: the interpreter and bytecode VM never consult it, so an
unannotated program produces the same values and the same output as before.

## Reproduction of the finding

The finding is that a gradual type hint carried no static check. On
`origin/main` the hint was not even reachable by the analyzer: the pre-existing
`tests/type_annotation_test.rs` (read at `target/tmp/base`, an `origin/main`
worktree) documents that `set x : number to 1` died in the parser with
`Expected 'to' but got Colon`, so the analyzer had no annotation model to
contradict. The front end can be exercised without the CLI:

```
set x : number to "hello"
say x
```

After the change, `front_end_error(...)` (lex → parse → analyze) returns
`Error::Analyzer("... 'x' ... number ... text", span 1:7)` instead of a parser
refusal, and an unannotated program is still accepted and prints the same
output. This is pinned by
`annotated_binding_with_a_contradicting_value_is_rejected`, which asserts both
the named types and the span at the declaring colon.

## Tests added

| Test | Edge class covered |
|---|---|
| `annotated_binding_with_a_contradicting_value_is_rejected` | type mismatch; analyzer error with span |
| `edge_a_reassignment_to_a_declared_binding_is_checked` | type mismatch on rebinding |
| `edge_union_and_optional_annotations_accept_each_member_and_reject_others` | union/optional annotations, empty text, zero boundary |
| `edge_generic_list_annotations_check_element_types` | generic and nested lists, empty list, mixed unknown elements, type mismatch |
| `edge_gradual_unknown_coerces_without_a_false_diagnostic` | gradual unknown (unannotated name, call, record lookup, index, `anything`), `nothing` boundary |
| `dynamic_programs_without_annotations_behave_identically` | dynamic compatibility with no annotations |
| `annotated_runtime_values_are_unchanged` | annotations erased at runtime |
| `edge_parameter_contradiction_names_the_argument_and_points_at_parameter` | argument contradiction at call site with parameter span; singleton/second argument indexing |
| `edge_parameter_annotations_flow_into_the_body` | parameter type flows into body; reassignment contradiction |
| `edge_return_contradiction_points_at_return_annotation` | `give back`/`return` contradictions; union-compatible and unknown returns |
| `edge_constant_annotation_is_checked` | constant annotation contradiction and union constant |
| `edge_field_annotation_checks_default_and_assignment` | field default and `set Object.x` contradictions |
| `edge_field_annotation_is_checked_through_extends` | inherited field annotation checked in a subclass |
| `edge_method_annotations_are_checked` | method argument and return contradictions |
| `edge_inherited_method_annotations_are_checked` | inherited method signature enforcement |
| `edge_unrelated_receivers_are_not_checked_against_a_user_method_signature` | no false positive on a same-named method of another type |
| `edge_two_objects_may_share_a_method_name_with_different_annotations` | per-object method signatures stay independent |
| `edge_function_literal_parameters_still_refuse_annotations` | malformed parameter annotation on literals |
| `edge_malformed_annotations_return_errors` | malformed/doubled/missing annotations on all hosts |
| `edge_type_words_outside_an_annotation_stay_ordinary_names` | type words remain non-reserved identifiers |
| `edge_deeply_nested_list_annotation_is_reported_not_overflowed` | nesting/resource limit guard |
| `edge_formatter_preserves_annotations_and_their_checking` | formatter round-trip/idempotence and preservation of checks |
| `edge_an_annotation_on_a_later_line_reports_its_own_line` | span line/column on later-line contradictions |
| `edge_annotations_work_with_crlf_line_endings` | CRLF line endings, malformed refusal |
| `edge_annotation_on_a_unicode_identifier_is_checked` | Unicode identifier → span/type mismatch |
| `edge_the_bare_form_of_every_annotated_declaration_still_runs` | unannotated declaration parity |
| `edge_annotation_absent_present_malformed_and_doubled_on_all_five_hosts` | absent/present/malformed/doubled matrix on all five hosts |
| `every_unimplemented_type_declaration_is_still_refused` | malformed/unimplemented syntax refusals |
| `edge_the_complex_type_examples_are_refused_exactly_as_spec_says` | documented refusal messages and columns |
| `edge_a_binder_shadows_an_outer_annotation` | loop/catch binder shadowing an outer annotation; outer annotation still enforced without a shadow |
| `edge_a_nested_function_does_not_overwrite_an_outer_signature` | nested function/module function-name shadowing; outer signature preserved; inner call checked against the shadowing declaration |
| `edge_a_union_typed_value_is_not_admitted_by_a_narrower_declaration` | value-side union requires every member; widening still accepted |
| `edge_field_assignment_through_this_is_checked` | in-method `set this.x` field assignment checked against `has` annotation |

Mandatory edge-case matrix coverage:
- empty — covered by empty list and empty text annotations.
- singleton — covered by single-element lists and one-argument calls.
- boundary — covered by `nothing` where admitted, zero, and named type boundaries.
- out_of_bounds — N/A: annotations do not alter runtime indexing; existing index bounds tests cover it.
- type_mismatch — covered by binding, constant, field, argument and return contradictions.
- numeric_boundary — N/A: annotations check value kinds, not numeric ranges; numeric edge tests are unchanged.
- unicode — covered by the Unicode identifier annotation test and CRLF test.
- nesting_recursion — covered by nested `list of list of` and the deep-list nesting guard.
- duplicate_missing_keys — covered by doubled and missing-type annotation refusals; record key rules are unchanged.
- malformed_input — covered by the malformed/doubled annotation matrix and the dedicated malformed test.
- resource_limit — covered by the 64-level type-annotation nesting bound.

## Gates

Resumed run: the implementation and tests were already merged. The tree was
re-verified from scratch, not re-implemented. Exact observed results:

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass (exit 0) |
| cargo clippy --all-targets -- -D warnings | pass (exit 0) |
| cargo test --lib | 864 passed, 0 failed, 0 ignored |
| cargo test --test gradual_type_annotation_test | 27 passed, 0 failed, 0 ignored |
| cargo test --test type_annotation_test | 18 passed, 0 failed, 0 ignored |
| `RBOPS_BASE_REF=origin/main ../rbops/verify.sh phase-166` (cargo test) | 3955 passed, 0 failed |
| `RBOPS_BASE_REF=origin/main ../rbops/verify.sh phase-166` | VERIFY PASS |

The full gate also ran the doc/example sweep (`examples/*.rb`,
`modules/*.rb`), the test-policy checks (30 Rust tests, 27 `edge_*`, 57
failure-asserting tests, no newly skipped tests) and the diff-hygiene checks.

The gate was invoked with `TERM` unset because this shell exports
`TERM=dumb`; see FINDINGS.md. With `TERM=dumb`, the unrelated
`repl_color_test::the_banner_is_ascii_when_asked_and_unicode_otherwise` fails
because that variable legitimately forces the ASCII banner. It is not touched by
this phase and passes with the non-interactive environment the gate runs in.

## Review fix round 1

- `src/analyzer.rs`: `function_signatures` is now a per-scope stack pushed and
  popped with `push_scope`/`pop_scope` (and reset with the other annotation
  maps), and both lookups (`Expr::Call` checking and `infer_type`) resolve the
  nearest visible declaration. A function declared inside another function
  body or a `module` no longer overwrites an outer same-named function's
  signature for calls outside that scope.
- `tests/gradual_type_annotation_test.rs`: adds
  `edge_a_nested_function_does_not_overwrite_an_outer_signature`, covering the
  outer call accepted and run against the outer function, the outer call
  rejected against the outer parameter, the inner call checked against the
  shadowing declaration, and a module-local function not leaking out.
- `docs/GRAMMAR.md` §4.6: both `method_decl` productions document the optional
  `':' type_expression` return annotation the parser/analyzer accept.
  `tests/keyword_reservation_test.rs` adds annotated samples for both forms;
  `tests/doc_blocks_fragments.txt` and `tests/doc_blocks_runs.txt` move their
  `docs/GRAMMAR.md` line keys by the five added lines.
- Re-ran `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --lib` (864 passed), `cargo test --test gradual_type_annotation_test`
  (27 passed), `cargo test --test keyword_reservation_test` (47 passed) and
  `cargo test --test doc_blocks_test` (30 passed).

## Review fix round 2

- **BLOCKER (nested return check)** `src/analyzer.rs`: `return_stack` now holds
  `Option<(String, TypeExpr, Span)>` and **every** callable body pushes an entry —
  `Statement::Function`, `Statement::Method` and `Expr::FunctionLiteral` push
  `Some(..)` when the declaration carries a return annotation and `None`
  otherwise, and always pop after the body. A `give back`/`return` stops at the
  nearest entry, so a `None` barrier keeps a nested unannotated function, method
  or function literal from being checked against an enclosing annotated
  declaration's return type, while a nested annotated function is still checked
  against its own annotation and the outer body's own `give back` is still
  checked after the nested body returns.
  Test: `edge_a_nested_unannotated_function_is_not_checked_against_the_outer_return`.
- **MAJOR (annotated `set` scope)** `src/analyzer.rs`: verified against
  `Analyzer::declare_assigned` and `Vm::set_var` — a `set` writes to the
  innermost live scope that already holds the name and to the program's own
  scope otherwise, so `bind_variable_type`'s fallback to the program scope is the
  same scope `declare_assigned` binds the name in, and the type is the type of
  the variable the VM writes. The real state leak the finding also names —
  `load_annotations` clearing the annotation maps without clearing
  `typed_scopes` — is fixed: `load_annotations` resets `typed_scopes` to
  `vec![HashMap::new()]`, so a second `analyze` on one analyzer never inherits a
  previous program's types. The doc comment on `bind_variable_type` now says why
  the program scope is the fallback.
  Test: `edge_an_annotated_set_lands_where_the_vm_writes_it`.
- **MINOR (arithmetic inference)** `src/analyzer.rs`: `infer_type` returns
  `Number` for `-`/`*`/`/`/`mod` only when **both** operands infer `Number`, and
  for unary `-` only when its operand infers `Number`; anything else is
  `Anything` (the gradual unknown).
  Test: `edge_arithmetic_over_unknown_operands_is_the_gradual_unknown`.
- **MINOR (method receiver docs)** `SPEC.md` "Type Annotations" and
  `docs/GRAMMAR.md` §4.6 now state that a method's parameter annotation is
  checked when the receiver is the object declaration itself or `this`, and that
  any other receiver (a variable holding an object) is the gradual unknown;
  `tests/doc_blocks_*.txt` line keys were moved for the edited sections.
  Test: `edge_a_variable_receiver_is_the_gradual_unknown_for_method_parameters`.
- Re-ran `cargo fmt --all -- --check` (pass), `cargo clippy --all-targets -- -D
  warnings` (pass), `cargo test --lib` (864 passed), `cargo test --test
  gradual_type_annotation_test` (31 passed), `cargo test --test
  type_annotation_test` (18 passed), `cargo test --test keyword_reservation_test`
  (47 passed), `cargo test --test doc_blocks_test` (30 passed).

## Invariants touched

- No runtime invariant changed: `Program.annotations` is erased static metadata
  and unannotated programs behave identically.
- `set`, `to … end`, `constant`, `object`/`has`, the `Value` variants, the
  `Error` variants and existing tests in `tests/` remain compatible. The tests
  that explicitly pinned the old "annotations are Not implemented" state were
  rewritten as directed by SPEC.md's own note that they must change when the
  implementation lands.

## Known gaps / follow-ups

- `record of`, `object`, `function`, generic `name of …`, `needs`/`gives`, the
  `as` spelling and `identifier of type` parameters remain Not Implemented and
  are still marked so in SPEC.md and docs/GRAMMAR.md.
- Type checking is deliberately gradual/shallow: unannotated values, calls
  without return annotations and property/index/lookup results infer `anything`,
  so contradictions those expressions hide are not reported; richer inference is
  a future phase.
- Runtime values are not enforced against annotations; the gate is static
  (`rb run` executes the value the program wrote).
- Ambient `TERM=dumb` makes the unrelated `repl_color_test` fail → FINDINGS.md.
