# Phase 133 — Make `this.method()` dispatch to the receiver's method on both engines

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +8 −0 | added the internal `THIS_TYPE_NAME` binding name a method call uses to remember its receiver's object type |
| src/interpreter.rs | +8 −0 | `call_method` resolves a `this` receiver through that binding to the enclosing object type, and binds it beside `this` on every method call; `user_names` hides the internal name |
| src/bytecode/vm.rs | +43 −10 | the bytecode `call_method` uses the same hidden type binding to resolve `this.method()`, and `call_function` installs it beside `this`; the receiver value is still the `this` binding, not the type record, and the module/`map` fallbacks now key off that same receiver spelling |
| src/bytecode/format.rs | +4 −4 | updated the line citations the NATIVE.md study test pins after the implementation shifted three symbols |
| NATIVE.md | +2 −2 | the study's line citations follow the shifted `call_function` and tree-walker symbols |
| src/debugger.rs | +74 −0 | the hidden type binding is kept out of `frame_locals`, `Frame::capture` and `is_program_name`, so `.locals`, `:frame` and the stop prompt never show it; a unit test pins both walks |
| tests/bytecode_vm_test.rs | +331 −0 | 10 differential tests for self-calls, inheritance, shadowing, recursion, field/method name overlap, parent-declared virtual dispatch, captured and escaped closure dispatch, and the missing-method failure |

## Tests added
| Test | Edge class covered |
|---|---|
| this_method_calls_the_receivers_method | self-call + inherited call on both engines |
| this_self_calls_agree_on_both_engines | differential self-call, inherited call, missing method |
| edge_this_dispatches_through_a_two_level_chain | nesting_recursion (two-level inheritance) / zero arguments |
| edge_this_dispatches_to_a_method_shadowed_by_the_child | method shadowed by the child |
| edge_this_in_a_parent_method_dispatches_to_the_child_override | virtual dispatch from a parent-declared method to the child override |
| edge_this_in_a_function_literal_dispatches_to_the_receiver | nesting_recursion (`this.method()` captured by a function literal) |
| edge_an_escaped_function_literal_dispatches_this_after_the_method_returns | nesting_recursion (captured `this.type` survives after the method frame is gone) |
| hidden_this_type_binding_is_not_a_frame_binding | internal name is filtered from `.locals` and `:frame` listings |
| edge_this_keeps_a_field_and_a_method_of_one_name_apart | duplicate/missing names (field and method of one name) |
| edge_this_calls_itself_with_a_base_case | nesting_recursion (recursion through `this`) |
| edge_this_missing_method_names_the_missing_method | asserts a failure is produced; missing method is a catchable RuntimeError naming it |

## Test-requirement matrix
| Row | Status |
|---|---|
| empty | N/A — the change dispatches a call; an empty object has no method to call |
| singleton | covered — `edge_this_dispatches_through_a_two_level_chain` calls a zero-argument inherited method |
| boundary | covered — `edge_this_keeps_a_field_and_a_method_of_one_name_apart` pins the field/method boundary |
| out_of_bounds | N/A — no index or length operation is added |
| type_mismatch | N/A — `this` is always the receiver value a method call bound; no new user-facing coercion |
| numeric_boundary | N/A — no arithmetic is added or changed |
| unicode | N/A — no text handling is added or changed |
| nesting_recursion | covered — two-level inheritance and `this` recursion with a base case |
| duplicate_missing_keys | covered — field/method name overlap and a missing method |
| malformed_input | N/A — parser and analyzer rules are unchanged; `this` is already a valid primary |
| resource_limit | N/A — recursion through `this` uses the existing call-depth limit; no new unbounded path |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 734 passed, 0 failed |
| cargo test --test bytecode_vm_test | 85 passed, 0 failed |
| cargo test --test object_model_test | 39 passed, 0 failed |
| cargo test --test index_words_test | 37 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-133 | pass (preflight clean; build checks skipped by preflight design) |

## Invariants touched
- None. `this` still prints as its record (`{x: 7}`); only the resolution of
  `this.method()` changed, and an unknown method stays a clean RuntimeError.

## Known gaps / follow-ups
- None.
