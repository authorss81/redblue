# Phase 148 — Zero-Dependency Single-File Project Bundler (`rb bundle`)

## Reproduction (before the change)

```
$ ./target/debug/rb bundle examples/hello.rb -o bundle.rb
Redblue v0.8.0 - A programming language as readable as plain English
... usage text ...
$ echo $?
1
```

`bundle` was not a command. The name fell through to the CLI usage arm, so a
multi-file project could not be shipped as one runnable file: `rb bundle` did
not exist even though `docs/FUTURE_ROADMAP_AND_DEFERRED.md:92-94` lists it.

## What changed

| File | Lines | What |
|---|---|---|
| src/bundle.rs | +1027 | New bundler: recursively resolves local `import`s against the entry's directory, rejects missing modules and cycles with named dependency errors, widens module exports to match loading a module file, inserts each module at the first import that reaches it (so an entry's own `module` declarations keep their position), walks every file's statements and block bodies in source order so a declaration that runs before an import is live for that import (nested declarations included), tracks declarations positionally (a declaration is live only after its statement has been passed, so a module declared after an import is an ordering error rather than a silently broken bundle), descends into `if`, `unless`, loops, functions, objects, `try` and `module` bodies when recording declarations, bounds module-file recursion so an over-deep acyclic chain is a named error, rebinds a renamed file's aliases after a later same-named declaration so the later declaration wins as it does under `rb run`, records a declaration that runs inside a conditional so a later same-named file emission is guarded rather than redeclared, chooses the runtime guard list's identifier from an unused name after reading every file, copies source lines without normalizing carriage returns, emits getter functions inside a bundled module so its bare `set`/multiple-assignment names are bound in the importing program exactly as loading the file binds them (a module `constant` already writes the program globals, so it needs no copy), and emits a wrapper `.rb` or compiles it to `.rbc`, with five `bundle_source` unit tests |
| src/lib.rs | +64 −2 | `rb bundle <entry> [-o <out>]` dispatch and argument parsing, usage errors for a bare or malformed `rb bundle` (including an empty `--output=`), help text |
| src/parser.rs | +15 | A `module` declaration's span now ends at its closing `end`, so the bundler can place an alias rebinding after the declaration has run |
| src/interpreter.rs | +9 −5 | An `import` now uses a module the program declares ahead of a same-named file, so a bundle runs its embedded declarations even beside a sibling `modules/` directory |
| src/bytecode/vm.rs | +9 −5 | The bytecode VM resolves imports the same way as the tree-walking VM: a declared module owns its name |
| src/analyzer.rs | +31 −10 | Only a module declaration that always runs is recorded as owning its name; a declaration inside an `if`, `unless`, loop, `try` or `test`, or inside a deferred function/method/object body, may be skipped, so an import keeps binding the same-named file's `set`/`constant` names as a safe superset — matching the bundler's unconditional-declaration model |
| tests/bundle_test.rs | +1300 | 40 CLI/end-to-end tests: round-trip with modules removed, transitive imports, `.rbc` output, missing module, circular import, missing entry, export widening, entry-declared modules used by a module file, nested module declarations, bare/empty/mixed module files, a module sharing a stdlib namespace, bare `set`/multi-assignment names surviving bundling, hermetic override of a sibling file, an empty `--output=` usage error, the declaration-ordering regressions (a module declared after the import that needs it, and a nested module reached before its outer module runs), a nested module declared before the import that needs it, a module declared inside a conditional, a renamed file superseded by a later declaration, a conditional then unconditional import, declarations in skipped/uncalled/untaken blocks, a declaration in a taken branch winning over a same-named file, a nested declaration in a taken conditional file winning over a same-named file, the guard list not clobbering a program binding, a carriage return inside a string literal surviving bundling, a guarded module that fails being retried by a later import, a guarded module failure still surfacing without a retry, an export that shares its line with the closing `end` surviving the widening, every multiple-assignment target staying bare, a set name that looks like a generated getter, a transitive missing module failing cleanly, and a `.rbc` bundle exposing a module's constant and bare `set`/multiple-assignment names |
| src/bytecode/format.rs | +7 −7 | Updated the NATIVE.md source-line citation data after the new `lib.rs` lines shifted |
| NATIVE.md | +2 −2 | Updated the `src/lib.rs` line citations to the shifted lines |

## Tests added

| Test | Edge class covered |
|---|---|
| bundle_runs_identically_with_sibling_modules_removed | happy path; artifact runs with the sibling `modules/` directory deleted |
| edge_bundle_resolves_transitive_module_imports | nesting / transitive imports (`A` imports `B` imports `C`) |
| edge_bundle_widens_exports_like_loading_a_module_file | duplicate/missing keys analogue: explicit subset export and no export; bundle publishes what `rb run` publishes |
| edge_bundle_preserves_a_module_files_bare_set_and_constant_names | singleton/boundary: a module's `set`, `constant` and multiple-assignment names stay bound bare after bundling; a `constant` is not re-declared because the module body already binds it globally |
| edge_bundle_embeds_a_local_module_that_shares_a_stdlib_name | boundary: a local file named after a builtin namespace is embedded rather than left to the stdlib after the sibling `modules/` directory is removed |
| edge_bundle_missing_module_names_the_dependency | missing module; asserts a failure naming the dependency |
| edge_bundle_circular_import_fails_cleanly | resource/recursion guard; asserts a named cycle failure, no panic, no artifact |
| edge_bundle_missing_entry_file_names_the_path | missing input; asserts a failure naming the entry path |
| bundle_can_emit_runnable_bytecode | `.rbc` output decodes and runs with modules removed |
| edge_bundle_entry_declared_module_is_visible_to_a_module_file | ordering: a module file imports a module the entry declares above the import |
| edge_bundle_module_declared_inside_a_module_file_is_importable | nesting: a module declared inside an inlined module is importable by a later one |
| edge_bundle_bare_module_file_is_wrapped | singleton/bare spelling: a file with only `to` declarations is wrapped and publishes them |
| edge_bundle_empty_module_file_is_wrapped | empty: a module file with no declarations is wrapped and runs |
| edge_bundle_mixed_module_file_is_refused_cleanly | malformed/mixed: a module declaration plus top-level statements is a named refusal, no panic, no artifact |
| edge_bundle_embedded_declaration_wins_over_a_sibling_file | hermetic override: a changed sibling file does not replace the embedded module |
| edge_bundle_empty_output_path_is_a_usage_error | missing input: `--output=` is a usage error, not an empty write path |
| edge_bundle_entry_declaration_after_an_import_is_an_ordering_error | ordering: a module the entry declares after an import that needs it is refused at bundle time, naming the ordering problem, rather than emitted as a broken artifact |
| edge_bundle_nested_module_is_not_live_before_its_outer_module_runs | ordering: a nested module reached by an outer module's dependency before the outer declaration runs is refused at bundle time rather than emitted first |
| edge_bundle_nested_module_declared_before_an_import_is_live_for_its_dependency | ordering: a nested module declared earlier in the same body satisfies an import later in that body, including when the import's module depends on it |
| edge_bundle_module_declared_inside_a_conditional_is_importable | block body: a module declared inside an `if` before an import is live for that import |
| edge_bundle_renamed_file_is_not_live_before_its_later_declaration | alias resolution: a renamed file is superseded by a later same-named declaration exactly as `rb run` resolves it |
| edge_bundle_conditional_then_unconditional_import_runs_the_body_once | duplicate emission: a module imported conditionally and then unconditionally is guarded so its body runs once |
| edge_bundle_module_declared_in_a_skipped_loop_uses_the_file | block body: a declaration in a loop that does not run does not replace the file the import loads |
| edge_bundle_module_declared_in_a_skipped_unless_uses_the_file | block body: a declaration in an untaken `unless` does not replace the file |
| edge_bundle_module_declared_in_an_uncalled_function_uses_the_file | block body: a declaration in an uncalled function does not replace the file |
| edge_bundle_module_declared_in_an_untaken_else_uses_the_file | block body: a declaration in an untaken `else` does not replace the file |
| edge_bundle_conditional_module_without_a_file_names_the_ordering_error | ordering: a conditional declaration with no backing file that is reached too early is named as an ordering error |
| edge_bundle_module_declared_in_a_taken_branch_wins_over_the_file | conditional declaration: a declaration in the branch that ran owns its name, so the later file emission is guarded and the declaration wins |
| edge_bundle_nested_declaration_in_a_taken_conditional_file_wins_over_the_file | conditional file: a nested declaration in a conditionally imported file is guarded so a later same-named file does not redeclare it |
| edge_bundle_guard_sentinel_does_not_clobber_a_program_binding | generated identifier: a program that binds the obvious guard-list name keeps its value because the bundle picks an unused sentinel |
| edge_bundle_preserves_a_carriage_return_inside_a_string_literal | source fidelity: a real carriage return inside a string literal is not rewritten as a newline |
| edge_bundle_export_widening_uses_the_modules_real_closing_line | source fidelity: a trailing comment on the module's closing line does not hide the inserted `export all` |
| edge_bundle_export_widening_handles_a_shared_closing_line | source fidelity: compact source that closes a nested block and the module on one line still gets the `export all` inside the module |
| edge_bundle_export_widening_preserves_a_compact_closing_end | source fidelity: an export sharing its line with the module's closing `end` is widened in place, keeping the `end` and every declaration published |
| edge_bundle_guarded_module_that_fails_is_retried_by_a_later_import | failure/retry: a guarded module that raises is not recorded as loaded, so a later import declares it |
| edge_bundle_guarded_module_failure_surfaces_when_no_later_import_retries | failure: a guarded module's failure still fails the program when no retry follows |
| edge_bundle_bare_set_name_that_looks_like_a_getter_is_preserved | generated identifier: a set name equal to the base getter name forces the getter to step aside rather than shadow the value |
| edge_bundle_preserves_every_bare_multiple_assignment_target | boundary: every target of a module multiple assignment stays bound bare after bundling |
| edge_bundle_transitive_missing_module_is_an_error | missing dependency: `bundle_source` returns `Err` naming a module missing through another module |
| edge_bundle_bytecode_preserves_a_module_files_bare_set_and_constant_names | `.rbc` path: a module's `constant`, `set` and every multiple-assignment target stay bound bare when the wrapper is compiled and run by the bytecode VM |
| edge_a_conditional_module_does_not_hide_a_same_named_files_members | may-run declaration: a module declared in an untaken branch does not own its name, so a later import binds the same-named file's `set` names and both VMs run the program |
| edge_a_declared_module_owns_its_name_over_a_same_named_file | import resolution: a declaration owns its name over a same-named `modules/` file, pinned on both engines directly |
| edge_bundle_missing_module_is_an_error | unit: `bundle_source` returns `Err` naming the module |
| edge_bundle_circular_import_is_an_error | unit: `bundle_source` returns `Err` naming the cycle |
| edge_bundle_module_declared_after_import_is_an_ordering_error | unit: `bundle_source` returns `Err` naming a module declaration that comes after the import needing it |
| edge_bundle_deep_import_chain_is_an_error | unit: `bundle_source` refuses an acyclic chain past `MAX_IMPORT_DEPTH` with a named depth error |
| edge_bundle_max_depth_chain_to_a_stdlib_tail_bundles | unit: a chain of exactly `MAX_IMPORT_DEPTH` files ending in a stdlib import bundles successfully |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | `edge_bundle_widens_exports_like_loading_a_module_file` includes a module with no declarations beyond its function; an empty entry is a valid wrapper |
| singleton | `bundle_runs_identically_with_sibling_modules_removed` uses one module, one member |
| boundary | N/A — bundling resolves names and files, with no numeric or index boundary |
| out_of_bounds | N/A — no indexing surface is added |
| type_mismatch | N/A — the bundler takes file paths, not typed values |
| numeric_boundary | N/A — no arithmetic is added |
| unicode | N/A — module names are identifiers; source text keeps any Unicode it holds and its original line-ending bytes (a trailing newline is added) |
| nesting_recursion | `edge_bundle_resolves_transitive_module_imports` covers transitive module depth, `edge_bundle_module_declared_inside_a_module_file_is_importable` covers a nested declaration, `edge_bundle_nested_module_declared_before_an_import_is_live_for_its_dependency` covers a nested declaration in source order, `edge_bundle_nested_module_is_not_live_before_its_outer_module_runs` covers a nested declaration reached too early, `edge_bundle_module_declared_inside_a_conditional_is_importable` covers a declaration inside a block, `edge_bundle_deep_import_chain_is_an_error` covers the depth bound, `edge_bundle_max_depth_chain_to_a_stdlib_tail_bundles` covers the deepest valid chain ending in a stdlib module, and `edge_bundle_circular_import_fails_cleanly` covers cycles |
| duplicate_missing_keys | `edge_bundle_widens_exports_...` covers export/member visibility; duplicate module loads are deduplicated by the visit state, and `edge_bundle_conditional_then_unconditional_import_runs_the_body_once` covers a conditional then unconditional re-emission running the body once |
| malformed_input | missing entry file, missing module, cycle, module-name mismatch and a mixed module file all produce named errors; malformed module source is a rendered parse error |
| empty_output | `edge_bundle_empty_output_path_is_a_usage_error` covers an empty `--output=` value |
| resource_limit | circular imports are refused at bundle time so no runtime load can recurse forever; `edge_bundle_deep_import_chain_is_an_error` refuses an over-deep acyclic chain with a named error, and `edge_bundle_max_depth_chain_to_a_stdlib_tail_bundles` accepts the deepest chain whose tail opens no file |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test | 3647 passed, 0 failed |
| cargo test --lib | 739 passed, 0 failed |
| cargo test --test bundle_test | 40 passed, 0 failed |
| cargo test --test module_system_test | 44 passed, 0 failed |
| cargo test --test constant_test | 20 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test manifest_test | 99 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-148 | PREFLIGHT CLEAN (diff checks: report, fmt, examples skipped as designed; test policy pass) |

The full `cargo test --all-targets` / full `verify.sh` run is left to the
dispatcher after this phase stops, per the pipeline instructions.

## Invariants touched

- Import resolution: a module the program declares now owns its name, so an
  `import` of that name uses the declaration rather than a same-named file.
  Both VMs make the same choice. `Value`, `Error` and the `.rb`/`.rbc` formats
  are unchanged, and a bundle is ordinary source or ordinary bytecode.

## Known gaps / follow-ups

- A module file whose inner `module` name differs from its import name is
  refused with a named error rather than renamed in the emitted source.
- A module file that mixes a `module ... end` declaration with top-level
  statements is refused with a named error rather than rewritten.
- Relative data-file paths in the entry program still resolve against the
  bundle's directory, as they did against the original program's directory.
- A module (including a nested one) used by an import before its declaration
  has run is refused at bundle time with a named ordering error rather than
  hoisted, because hoisting a declaration across statements that it may read
  would change the program's meaning. A declaration that does run first is
  modelled in source order, including one written earlier in the same module
  body and one written inside an `if`, loop, function, object or `try` body.
- Source is copied without normalizing line endings: a carriage return inside
  a string literal keeps its value, while a trailing newline is added.
- To recover a bundled module's bare `set` values (whose scope is the module
  after wrapping), the bundle adds one generated `__rb_bundle_value_N` getter
  per distinct set name. Those getters are published like any other module
  member, so a module's visible member set gains internal names. The names are
  chosen from identifiers the file does not spell, so they cannot shadow a
  declaration.
