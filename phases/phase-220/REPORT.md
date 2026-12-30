# Phase 220 — Gradual Type Annotations and Unboxed Typed SSA Lowering Module (library-only; runtime wiring deferred)

## What changed

| File | Lines | What |
|---|---|---|
| src/bytecode/typed_ir.rs | +3019 | New public typed SSA IR and AST lowerer for annotated functions: `TypedType` (unboxed `Int`/`Float`/`Number`/`Bool`/`Text` plus lists, records, generics, unions and gradual `Anything`), unboxed typed ops, typed CFG blocks/phis/terminators, explicit widening/boxing conversions, deterministic environment/phi merging for `if`/`unless`/`while`, unsupported-construct fallback reporting, and a full SSA verifier (unique definitions, dominance, phi predecessor coverage, exact operand/result representation types, and rejection of dynamic tag dispatch on statically typed paths). |
| src/bytecode/mod.rs | +1 | Exposes the new `typed_ir` module. |
| tests/phase_220_typed_ssa_test.rs | +1007 | 28 acceptance/edge tests covering unboxed number/int/float, text and boolean paths, branch and loop phis, typed recursion, explicit gradual dynamic ops, fallback preservation, runtime parity, malformed annotations, invalid lowering, verifier rejection of smuggled dynamic dispatch, gradual `anything` conversion boundaries, order-independent branch merges, loop-body-only bindings, verifier rejection of gradual values in concrete slots, checked integer overflow widening, multiple-assignment arity/coercion, eager logical RHS parity, typed list membership, and mismatched-type equality. |

The lowering is additive: existing annotation parsing, analyzer checks, formatter behavior, dynamic interpreter and bytecode VM execution paths are unchanged. `lower_typed_program` omits functions with no parameter/return annotation, records unsupported annotated functions in `fallbacks` so they keep running dynamically, and returns concrete type/verification errors when a statically typed path is contradictory.

**Integration status:** this phase ships a library-only lowering/verification API. `lower_typed_program` and `lower_typed_function` currently have no production caller in `compile_source` or the bytecode VM; runtime execution still uses the existing dynamic engines. Wiring verified typed SSA into an execution backend is a follow-up phase.

**Review round 1 fixes:** `anything` values can no longer flow into concrete unboxed return/phi/argument slots through the lenient source compatibility predicate; concrete values crossing into `anything` emit an explicit `BoxValue` instruction, while gradual-to-concrete representation changes report `Unsupported` so the function falls back. Loop variables first bound only inside a `while` body now receive an `anything` header phi with an entry `Undefined` input instead of silently degrading to `LoadGlobal`. `unify_types` handles `Anything` symmetrically so branch merge types are independent of branch order. `SetMultiple` validates its name/value arity instead of truncating with `zip`.

**Review round 3 fixes:** Equality lowering now routes list/record comparisons to `DynamicBinary` whenever both static types can describe runtime-equal values (`runtime_equality_may_succeed`), including nested `List` element types that differ only by numeric representation (`List(Int)` vs `List(Number)` or `List(Float)`). Previously only `left_ty == right_ty` was treated dynamically, which mis-folded `items is [1]` for a `list of number` parameter and `[1] is [1.0]` to a constant `no`. Added `edge_typed_list_equality_keeps_numeric_representations_dynamic`. Also corrected this report's wording: the runtime-parity checks execute the existing dynamic engine separately from typed lowering because the typed IR has no execution backend yet; they verify dynamic-engine semantics and emitted ops, not execution equivalence of the lowered IR.

**Review round 2 fixes:** Integer `Add`/`Sub`/`Mul` now lower through `IntCheckedBinary`, which widens to `Float` instead of wrapping at `i64`; `IntBinary` is restricted to comparisons and the verifier rejects raw arithmetic through it, while loop-carried `Int` variables widen to `Float` header phis. Typed `in` now lowers to `ListContains` for statically typed lists, rejects non-list static right operands, and the verifier rejects dynamic `In` dispatch on fully static operands. Mismatched-type equality stays an explicit constant `false`/`true` with runtime parity tests. The duplicate numeric equality arm was removed. `and`/`or` remain eager because both the tree-walking interpreter and bytecode VM evaluate both operands (the existing `shape/logical-operators-short-circuit-is-not-special` corpus entry pins this); new tests cover side-effecting and failing RHS parity. New tests also pin `SetMultiple` arity rejection and declared-RHS coercion.

## Reproduction of the finding

Before this phase, annotated functions carried only erased annotation metadata and analyzer checks; there was no typed SSA lowering. Creating the acceptance test first produced the expected baseline failure:

```
error[E0432]: unresolved import `redblue::bytecode::typed_ir`
  --> tests/phase_220_typed_ssa_test.rs:4:24
```

After adding the module, an annotated `add(a : number, b : number) : number` lowers to unboxed `NumberBinary { op: Add }` with zero dynamic ops, while the same unannotated function is left untouched and both print `5`.

## Tests added

| Test | Edge class covered |
|---|---|
| `typed_number_function_lowers_to_unboxed_ops_without_dynamic_dispatch` | happy path; unboxed typed number op and zero dynamic dispatch |
| `unannotated_functions_are_left_dynamic_and_not_typed_lowered` | gradual opt-in; failure assertion for explicit typed lowering request |
| `annotated_and_bare_functions_still_print_the_same_values` | runtime compatibility between annotated and dynamic engines |
| `typed_number_function_mixes_int_literals_and_explicit_widening` | type coercion boundary: integral literals widen explicitly into unboxed `number` arithmetic |
| `integral_only_typed_function_uses_int_ops_and_widens_at_boundary` | unboxed `IntCheckedBinary` path, `IntToFloat` widening, no raw `IntBinary` arithmetic |
| `typed_if_merges_branch_values_with_phi_and_no_dynamic_dispatch` | branching CFG, phi merge, no dynamic dispatch |
| `typed_while_loop_uses_header_phis_without_dynamic_dispatch` | loop CFG, entry/back-edge header phis, zero-initialized loop variables |
| `typed_text_and_boolean_paths_use_unboxed_operations` | typed text concatenation and boolean logic |
| `typed_recursive_call_stays_typed_without_dynamic_dispatch` | nested control flow and typed recursive call |
| `gradual_anything_parameter_keeps_explicit_dynamic_operations` | gradual `anything` boundary uses explicit `DynamicBinary` |
| `edge_type_mismatch_in_typed_expression_is_rejected` | failure assertion: text plus number rejected by typed lowering |
| `edge_unsupported_statement_is_reported_as_fallback_not_rewritten` | unsupported `for each` fallback plus unchanged runtime result |
| `edge_missing_function_is_reported_clearly` | failure assertion: missing function diagnostic |
| `edge_verifier_rejects_dynamic_dispatch_smuggled_into_typed_path` | failure assertion: verifier rejects `DynamicBinary` on statically typed numbers |
| `edge_empty_body_for_typed_return_is_rejected` | empty body / implicit `nothing` return against typed return |
| `edge_unknown_annotation_is_rejected_with_a_clear_parse_error` | malformed annotation produces named parse diagnostic |
| `edge_anything_value_cannot_flow_into_concrete_return_slot` | failure assertion: boxed `anything` return falls back instead of entering an unboxed `number` slot |
| `edge_branch_only_binding_is_order_independent` | branch-order symmetry: missing binding in either branch yields the same `anything` phi with explicit boxing |
| `edge_variable_bound_only_in_loop_body_is_carried_by_header_phi` | loop body-only binding carried through an entry `Undefined`/back-edge phi; concrete return falls back |
| `edge_verifier_rejects_gradual_value_in_concrete_return_and_phi` | failure assertion: verifier rejects `anything` in a concrete return slot and in a concrete phi |
| `edge_int_arithmetic_overflow_widens_instead_of_wrapping` | numeric boundary: `2^53 * 2^53` lowers to checked widening instead of wrapping; verifier rejects raw `IntBinary` arithmetic; dynamic f64 answer parity |
| `edge_multiple_assignment_arity_mismatch_is_rejected` | failure assertion: mismatched `SetMultiple` name/value counts return `ArityMismatch` |
| `multiple_assignment_coerces_declared_rhs_values` | declared-type coercion of both multiple-assignment RHS values and runtime parity |
| `edge_logical_operators_evaluate_rhs_eagerly_matching_dynamic_engine` | side-effecting and failing RHS covered; eager evaluation order and runtime parity |
| `typed_membership_lowers_to_typed_list_check_without_dynamic_dispatch` | typed `in` lowers to `ListContains`; verifier rejects dynamic membership on static operands |
| `edge_typed_membership_with_text_haystack_is_rejected` | failure assertion: typed `in` over a text haystack is refused at lowering |
| `edge_mismatched_type_equality_lowers_to_constant_false_and_runs_equal` | mismatched-type `is`/`is not` lower to constants and match runtime output |
| `edge_typed_list_equality_keeps_numeric_representations_dynamic` | runtime-compatible list types with differing numeric element representations stay dynamic instead of folding to constants |

Mandatory test floor: 28 new `#[test]` functions, 18 named `edge_*` tests, and multiple explicit failure assertions (`is_err()` / `Err(...)`), with no ignored or skipped tests.

Mandatory edge-case matrix coverage:

- **Empty / zero**: `edge_empty_body_for_typed_return_is_rejected`; zero-initialized loop state in `typed_while_loop_uses_header_phis_without_dynamic_dispatch`; loop-body-only binding entry `Undefined` in `edge_variable_bound_only_in_loop_body_is_carried_by_header_phi`.
- **Singleton and boundary**: parameter/return conversion boundary covered by `integral_only_typed_function_uses_int_ops_and_widens_at_boundary` and `typed_number_function_mixes_int_literals_and_explicit_widening`.
- **Out of bounds**: value-id, block-id and operand range checks are enforced in `verify_typed_function`; existing runtime indexing behavior is unchanged.
- **Type mismatch**: `edge_type_mismatch_in_typed_expression_is_rejected`, `edge_verifier_rejects_dynamic_dispatch_smuggled_into_typed_path`, `edge_anything_value_cannot_flow_into_concrete_return_slot`, `edge_verifier_rejects_gradual_value_in_concrete_return_and_phi`, and typed operand checks in the verifier.
- **Type coercion boundaries**: exact integral literals use `Int`, integer arithmetic uses checked widening via `IntCheckedBinary` (overflowing `2^53 * 2^53` widens rather than wrapping), fractional literals use `Float`, declared `number` uses `NumberBinary`, mixed numeric paths widen explicitly, and concrete-to-`anything` values box explicitly via `BoxValue` while gradual-to-concrete conversions fall back.
- **Unicode and escapes**: N/A; lexer/parser text handling and source grammar were not changed.
- **Nesting and recursion**: `typed_if_merges_branch_values_with_phi_and_no_dynamic_dispatch`, `typed_while_loop_uses_header_phis_without_dynamic_dispatch`, `edge_branch_only_binding_is_order_independent`, and `typed_recursive_call_stays_typed_without_dynamic_dispatch`.
- **Duplicate and missing keys**: N/A for typed scalar lowering; missing function is covered by `edge_missing_function_is_reported_clearly`; record construction/property behavior is unchanged and dynamic.
- **Malformed input**: `edge_unknown_annotation_is_rejected_with_a_clear_parse_error`; existing annotation suites still pass.
- **Resource and state**: block/value limits (`MAX_TYPED_BLOCKS`, `MAX_TYPED_VALUES`) are enforced during lowering and verification; unsupported statements fall back instead of producing incorrect IR.

## Gates

Observed locally in this tree before writing this report:

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass (exit 0) |
| cargo clippy --all-targets -- -D warnings | pass (exit 0) |
| cargo test --lib | 1167 passed, 0 failed, 0 ignored |
| cargo test --test phase_220_typed_ssa_test | 28 passed, 0 failed, 0 ignored |
| cargo test --test generic_type_annotation_test | 31 passed, 0 failed, 0 ignored |
| cargo test --test gradual_type_annotation_test | 39 passed, 0 failed, 0 ignored |
| cargo test --test type_annotation_test | 18 passed, 0 failed, 0 ignored |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-220"` | run as the final command after this report |

## Invariants touched

- Annotation parsing, erased annotation metadata, analyzer diagnostics, formatter output, interpreter behavior, and bytecode VM behavior are unchanged.
- Typed lowering is opt-in through the new public `redblue::bytecode::typed_ir` API; unannotated functions are not included in `TypedIrProgram::functions`.
- Typed numeric/boolean/text paths use unboxed typed operations; gradual `anything`/record/union paths explicitly use dynamic operations; unsupported constructs are reported as fallbacks rather than silently mis-lowered.
- No existing tests were modified, weakened, ignored, or skipped.

## Known gaps / follow-ups

- **No production integration yet:** `lower_typed_program`/`lower_typed_function` are a library-only lowering/verification layer with no caller in `compile_source`, the bytecode VM, or the interpreter. The annotated-function runtime path therefore remains the existing erased-annotation/dynamic engine; executing verified typed SSA is a later phase.
- **Parity is structural, not executed:** because verified typed SSA has no execution backend yet, tests labelled "runtime parity" compare expected source semantics by running the dynamic engine and separately inspect the emitted typed ops; they cannot yet execute the lowered IR. True lowering-vs-dynamic execution parity requires a typed-IR interpreter or backend.
- Control-flow statements outside `if`/`unless`/`while` (for examples, `for each`, `for each ... from`, `repeat`, `try`, `break`, `skip`) are intentionally reported as fallbacks in this first lowering slice.
- Method calls, property access, indexing and function literals stay on explicit dynamic operations until typed object/list operations are modeled in a follow-up phase.
