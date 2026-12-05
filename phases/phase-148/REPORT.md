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
| src/bundle.rs | +430 | New bundler: recursively resolves local `import`s against the entry's directory, rejects missing modules and cycles with named dependency errors, widens module exports to match loading a module file, inserts each module at the first import that reaches it (so an entry's own `module` declarations keep their position), records nested module declarations, and emits a wrapper `.rb` or compiles it to `.rbc` |
| src/lib.rs | +64 −2 | `rb bundle <entry> [-o <out>]` dispatch and argument parsing, usage errors for a bare or malformed `rb bundle` (including an empty `--output=`), help text |
| src/interpreter.rs | +9 −5 | An `import` now uses a module the program declares ahead of a same-named file, so a bundle runs its embedded declarations even beside a sibling `modules/` directory |
| src/bytecode/vm.rs | +9 −5 | The bytecode VM resolves imports the same way as the tree-walking VM: a declared module owns its name |
| tests/bundle_test.rs | +375 | 14 CLI/end-to-end tests: round-trip with modules removed, transitive imports, `.rbc` output, missing module, circular import, missing entry, export widening, entry-declared modules used by a module file, nested module declarations, bare/empty/mixed module files, hermetic override of a sibling file, and an empty `--output=` usage error |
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
| edge_bundle_mixed_module_file_is_refused_cleanly | malformed/mixed: a module declaration plus top-level statements is a named refusal, no panic, no artifact |
| edge_bundle_embedded_declaration_wins_over_a_sibling_file | hermetic override: a changed sibling file does not replace the embedded module |
| edge_bundle_empty_output_path_is_a_usage_error | missing input: `--output=` is a usage error, not an empty write path |
| edge_bundle_missing_module_is_an_error | unit: `bundle_source` returns `Err` naming the module |
| edge_bundle_circular_import_is_an_error | unit: `bundle_source` returns `Err` naming the cycle |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | `edge_bundle_widens_exports_like_loading_a_module_file` includes a module with no declarations beyond its function; an empty entry is a valid wrapper |
| singleton | `bundle_runs_identically_with_sibling_modules_removed` uses one module, one member |
| boundary | N/A — bundling resolves names and files, with no numeric or index boundary |
| out_of_bounds | N/A — no indexing surface is added |
| type_mismatch | N/A — the bundler takes file paths, not typed values |
| numeric_boundary | N/A — no arithmetic is added |
| unicode | N/A — module names are identifiers; source text is copied verbatim, including any Unicode it holds |
| nesting_recursion | `edge_bundle_resolves_transitive_module_imports` covers transitive module depth, `edge_bundle_module_declared_inside_a_module_file_is_importable` covers a nested declaration, and `edge_bundle_circular_import_fails_cleanly` covers cycles |
| duplicate_missing_keys | `edge_bundle_widens_exports_...` covers export/member visibility; duplicate module loads are deduplicated by the visit state |
| malformed_input | missing entry file, missing module, cycle, module-name mismatch and a mixed module file all produce named errors; malformed module source is a rendered parse error |
| empty_output | `edge_bundle_empty_output_path_is_a_usage_error` covers an empty `--output=` value |
| resource_limit | circular imports are refused at bundle time so no runtime load can recurse forever |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 736 passed, 0 failed |
| cargo test --test bundle_test | 13 passed, 0 failed |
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
