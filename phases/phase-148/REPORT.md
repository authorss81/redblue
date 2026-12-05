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
| src/bundle.rs | +580 | New bundler: recursively resolves local `import`s against the entry's directory, rejects missing modules and cycles with named dependency errors, widens module exports to match loading a module file, inserts each module at the first import that reaches it (so an entry's own `module` declarations keep their position), walks every file's statements and block bodies in source order so a declaration that runs before an import is live for that import (nested declarations included), tracks declarations positionally (a declaration is live only after its statement has been passed, so a module declared after an import is an ordering error rather than a silently broken bundle), descends into `if`, `unless`, loops, functions, objects, `try` and `module` bodies when recording declarations, and emits a wrapper `.rb` or compiles it to `.rbc` |
| src/lib.rs | +64 −2 | `rb bundle <entry> [-o <out>]` dispatch and argument parsing, usage errors for a bare or malformed `rb bundle` (including an empty `--output=`), help text |
| src/interpreter.rs | +9 −5 | An `import` now uses a module the program declares ahead of a same-named file, so a bundle runs its embedded declarations even beside a sibling `modules/` directory |
| src/bytecode/vm.rs | +9 −5 | The bytecode VM resolves imports the same way as the tree-walking VM: a declared module owns its name |
| tests/bundle_test.rs | +736 | 18 CLI/end-to-end tests: round-trip with modules removed, transitive imports, `.rbc` output, missing module, circular import, missing entry, export widening, entry-declared modules used by a module file, nested module declarations, bare/empty/mixed module files, hermetic override of a sibling file, an empty `--output=` usage error, the two declaration-ordering regressions (a module declared after the import that needs it, and a nested module reached before its outer module runs), a nested module declared before the import that needs it, and a module declared inside a conditional |
| src/bytecode/format.rs | +7 −7 | Updated the NATIVE.md source-line citation data after the new `lib.rs` lines shifted |
| NATIVE.md | +2 −2 | Updated the `src/lib.rs` line citations to the shifted lines |

## Tests added

| Test | Edge class covered |
|---|---|
| bundle_runs_identically_with_sibling_modules_removed | happy path; artifact runs with the sibling `modules/` directory deleted |
| edge_bundle_resolves_transitive_module_imports | nesting / transitive imports (`A` imports `B` imports `C`) |
| edge_bundle_widens_exports_like_loading_a_module_file | duplicate/missing keys analogue: explicit subset export and no export; bundle publishes what `rb run` publishes |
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
| edge_bundle_missing_module_is_an_error | unit: `bundle_source` returns `Err` naming the module |
| edge_bundle_circular_import_is_an_error | unit: `bundle_source` returns `Err` naming the cycle |
| edge_bundle_module_declared_after_import_is_an_ordering_error | unit: `bundle_source` returns `Err` naming a module declaration that comes after the import needing it |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | `edge_bundle_widens_exports_like_loading_a_module_file` includes a module with no declarations beyond its function; an empty entry is a valid wrapper |
| singleton | `bundle_runs_identically_with_sibling_modules_removed` uses one module, one member |
| boundary | N/A — bundling resolves names and files, with no numeric or index boundary |
| out_of_bounds | N/A — no indexing surface is added |
| type_mismatch | N/A — the bundler takes file paths, not typed values |
| numeric_boundary | N/A — no arithmetic is added |
| unicode | N/A — module names are identifiers; source text keeps any Unicode it holds (line endings are normalized and a trailing newline is added) |
| nesting_recursion | `edge_bundle_resolves_transitive_module_imports` covers transitive module depth, `edge_bundle_module_declared_inside_a_module_file_is_importable` covers a nested declaration, `edge_bundle_nested_module_declared_before_an_import_is_live_for_its_dependency` covers a nested declaration in source order, `edge_bundle_nested_module_is_not_live_before_its_outer_module_runs` covers a nested declaration reached too early, `edge_bundle_module_declared_inside_a_conditional_is_importable` covers a declaration inside a block, and `edge_bundle_circular_import_fails_cleanly` covers cycles |
| duplicate_missing_keys | `edge_bundle_widens_exports_...` covers export/member visibility; duplicate module loads are deduplicated by the visit state |
| malformed_input | missing entry file, missing module, cycle, module-name mismatch and a mixed module file all produce named errors; malformed module source is a rendered parse error |
| empty_output | `edge_bundle_empty_output_path_is_a_usage_error` covers an empty `--output=` value |
| resource_limit | circular imports are refused at bundle time so no runtime load can recurse forever |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 737 passed, 0 failed |
| cargo test --test bundle_test | 18 passed, 0 failed |
| cargo test --test module_system_test | 41 passed, 0 failed |
| cargo test --test constant_test | 20 passed, 0 failed |
| cargo test --test bytecode_vm_test | 85 passed, 0 failed |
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
- Source is copied line by line: CRLF line endings are normalized to LF
  (including inside string literals) and a trailing newline is added.
