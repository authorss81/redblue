# Phase 162 — Enforce Capability-Based Security Sandboxing (`rb run --allow-*`)

## Reproduced wrong output
Before the change, `rb run` had no capability flags and the runtime gave an
imported module and the main program the host's full ambient authority. On the
pre-change binary (`target/debug/rb`):

```
$ cat target/tmp/repro162/write.rb
files.write("target/tmp/repro162/out.txt", "written without permission")
say files.read("target/tmp/repro162/out.txt")
$ ./target/debug/rb run target/tmp/repro162/write.rb
written without permission
exit=0
```

The write went through with no permission check and no flag could have refused
it: `rb run --allow-read file.rb` treated `--allow-read` as the path of the
program to run. `src/runtime.rs` dispatched `files.*`, `network.*` and the
module loader (`runtime::module_program`, `interpreter::module_source`) straight
to `std::fs`-backed calls, and the analyzer read imported modules unconditionally.

## What changed
| File | Lines | What |
|---|---|---|
| src/capability.rs | +900 | New capability module: `Capability` (`read`, `write`, `net`, `env`), `Sandbox` with `Denied`/`All`/`Paths` scopes, flag parsing (`--allow-read[=<path>]`, `--allow-write[=<path>]`, `--allow-net`, `--allow-env`), canonicalized path scoping that refuses any `..` segment, resolves symlinks so a link inside a root cannot escape, and rejects any path outside the granted roots, a process-wide `Mutex<Option<Sandbox>>` (`None` = default compatibility mode, every call allowed), `PermissionError:` messages naming the capability and its flag, and `guard()` — the single `NEEDS` table mapping runtime builtin names (`files_write`, `files_copy`, `network_get`, `path_list`, `zip_write`, `logging_set_destination`, …) to the capability they need. Ten unit tests in the module, including a registry drift walk over `BUILTIN_NAMES` and `MODULE_ONLY_BUILTINS` with explicit `UNGUARDED_EFFECTFUL` and `PURE_BUILTINS` classifications, a check that `path.same_file` guards both paths as reads, the logging write guard, the `PermissionError:` prefix on unresolvable real paths, and symlink escapes. Every capability flag — including `--allow-env` — engages the sandbox, so a flag that grants nothing (env has no shipped builtin) still denies read/write/net instead of failing open. `zip_write`/`tar_write` are write-of-argument-0 only because `formats::archive_entries` packs the entry contents supplied as values, never source paths named by those entries. |
| src/stdlib.rs | +36 −30 | `MODULE_ONLY_BUILTINS` beside `BUILTIN_NAMES` so the capability drift test walks module-only builtins too; `bytes_write` added to `EFFECTFUL_BUILTINS` because it writes a file; removed the duplicate `bytes_text` entry that had made the flat registry count 174 against the 173 in `SURVEY.md`. |
| src/runtime.rs | +9 −1 | `capability::guard(name, args, span)?` at the top of `builtin`, the one dispatch point both the interpreter and the bytecode VM call; `capability::check_read(path, span)` in `module_program`, with the `import` statement's span threaded in so an `import` needs the read capability and reports a denial at that line. |
| src/interpreter.rs | +36 −6 | `capability::check_read` with the `import` statement's span in `module_source` and `load_module`; `module_read_refusal` so the analyzer can ask whether an import would be denied. |
| src/bytecode/vm.rs | +9 −2 | `capability::check_read(path, span)` in `compile_module` at the bytecode VM's `import`, so a sandbox installed around a bytecode run refuses an unreadable module exactly as the tree-walking VM does. |
| src/analyzer.rs | +25 −1 | `Analyzer::refusal` carries the `PermissionError` an `import` hit, so a denied module is reported as `PermissionError` at the `import` instead of degrading into `Unknown variable` for every name the module would have exported; both module-name lookups carry the statement span. |
| src/lib.rs | +134 −62 | `pub mod capability`; `run_options` parses `rb run`'s flags in one place (`--profile`, `--allow-read`, `--allow-write`, `--allow-net`, `--allow-env` in any order ahead of the file, scoped with `=<path>`), installs the sandbox for the run whenever any capability flag (including `--allow-env`) is given, and restores the previous one afterwards. Known capability spellings after the file are refused unless introduced by `--`; ordinary arguments (including non-capability `--allow-*`) pass through. |
| tests/capability_test.rs | +700 | Nineteen tests: eighteen driving the real `rb` binary end to end and one running the bytecode VM with a sandbox installed. Every child run has a hard 30-second timeout and the loopback server has a bounded accept deadline, so no test can hang on a constrained network namespace. |

The sandbox is installed whenever at least one capability flag is given, so
default compatibility mode with no capability flag is unchanged: existing
examples, tests and modules keep their ambient authority. A denied call is an
ordinary catchable `Error::Runtime` whose message begins `PermissionError:`.

Any capability flag — including `--allow-env` — engages the sandbox.
`--allow-env` is parsed and accepted (and takes no path), but guards nothing
yet because the language exposes no builtin that reads the process environment
— `sys` has only `argv`, `parse` and `exit` — so there is no program-facing env
call to guard. The flag still activates deny-by-default, so `--allow-env` alone
denies filesystem and network access rather than silently leaving the host's
ambient authority in place; a security flag whose only effect was to turn the
sandbox off would be a fail-open. The capability table deliberately has no
invented `sys_env` row, and the unit tests pin the accepted flag, its denial of
read/write/net, and the end-to-end refusal of a file write under `--allow-env`
alone.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_default_compatibility_mode_keeps_files_and_imports_working | default compatibility mode; no flag keeps files + import working |
| edge_allow_read_denies_files_write_and_names_the_capability | asserts a failure; `files.write` denied, `PermissionError` names `"write"` and `--allow-write`, file not created |
| edge_allow_write_denies_files_read | asserts a failure; `files.read` denied, secret not printed |
| edge_scoped_read_allows_inside_and_denies_outside | allowlist matching: inside granted root succeeds, outside path refused |
| edge_scoped_read_rejects_a_parent_dir_escape | asserts a failure; `..` path escaping the granted root refused cleanly |
| edge_allow_net_absent_denies_network_get | asserts a failure; `network.get` refused with `PermissionError` naming `"net"` before any connection |
| edge_allow_net_grants_network_get | `--allow-net` lets a loopback request through; bounded non-blocking listener and a hard child timeout prevent a hung gate |
| edge_import_requires_the_read_capability | asserts a failure; import denied without read, rendered at the `import Fixture` line, allowed with `--allow-read=<root>` |
| edge_bytecode_vm_import_requires_the_read_capability | asserts a failure; bytecode VM import denied under a sandbox, allowed with `--allow-read=<root>` |
| edge_unknown_capability_flag_is_refused | malformed input; unknown flag exits non-zero, program does not run |
| edge_capability_flag_after_the_file_is_refused | malformed input; flag after the file refused as "before the file" |
| edge_profile_and_capability_flags_combine_in_either_order | `--profile` and capability flags compose in either order |
| edge_allow_env_flag_is_accepted | `--allow-env` accepted; `--allow-env=<path>` refused (no path) |
| edge_allow_env_alone_denies_files | asserts a failure; `--allow-env` alone engages deny-by-default and `files.write` is refused with `PermissionError`, file not created |
| edge_archive_write_under_a_write_only_grant_never_reads_a_source_path | asserts the security boundary; `zip.write`/`tar.write` under `--allow-write=<dir>` store the literal entry content and never read a host file named as an entry |
| edge_scoped_read_refuses_logging_destination_write | asserts a failure; `logging.set_destination(<file>)` needs the write capability and creates no log file |
| edge_scoped_symlink_escape_is_refused_for_read_and_write | symlink inside granted root pointing out refused for read and write; dangling symlink target not created |
| edge_program_arguments_after_a_double_dash_pass_through_verbatim | `--` separator lets capability-shaped arguments reach `sys.argv()` verbatim |
| edge_unknown_allow_spelling_after_the_file_reaches_the_program | ordinary `--allow-*` program argument passes through |
| capability::tests::edge_allow_env_alone_engages_a_deny_by_default_sandbox | accepted flag; no invented `sys_env` guard row; env alone engages the sandbox and denies read/write/net |
| capability::tests::edge_every_effectful_builtin_is_guarded_or_allowlisted | drift walk over the whole registry (`BUILTIN_NAMES` + `MODULE_ONLY_BUILTINS`): every builtin is guarded in `NEEDS` or explicitly audited in `UNGUARDED_EFFECTFUL` / `PURE_BUILTINS`, and every row names a registered builtin |
| capability::tests::edge_path_same_file_checks_both_arguments_under_a_scoped_read | asserts a failure; `path.same_file` refuses a path outside the granted root in either argument, not only the first |
| capability::tests::edge_unresolvable_real_path_denial_names_the_capability | asserts a failure; canonicalization failure on a scoped path still begins with `PermissionError:` |
| capability::tests::edge_logging_destination_needs_write_under_a_read_only_sandbox | `logging.set_destination(<file>)` refused without write, allowed inside a write root; `stdout`/`stderr` remain allowed |
| capability::tests::edge_scoped_read_rejects_a_parent_dir_escape | `..` escape refused; outside path refused; inside allowed |
| capability::tests::edge_scoped_root_refuses_a_symlink_that_leaves_it | symlink and dangling-symlink escapes refused by scoped read/write |
| capability::tests::edge_an_unknown_capability_flag_is_refused | unknown flag and empty `=` path refused |
| capability::tests::edge_a_granted_root_is_the_root_itself_and_its_children | boundary: root itself and children allowed, sibling prefix denied |
| capability::tests::edge_a_bare_flag_grants_every_path | singleton: a bare flag grants any path |
| capability::tests::edge_builtin_registry_has_no_duplicate_or_overlapping_names | regression: no duplicate in `BUILTIN_NAMES` / `MODULE_ONLY_BUILTINS`, no overlap, no duplicate `NEEDS` row |
| capability::tests::edge_empty_sandbox_denies_every_capability | asserts a failure; an empty sandbox denies read, write, net and env with `is_err()` |
| capability::tests::edge_lone_net_grant_leaves_files_denied_and_allows_net | singleton grant: `--allow-net` alone grants net and still denies read and write |

### Edge-case matrix
| Row | Status |
|---|---|
| empty | covered — empty `--allow-read=` path refused; empty sandbox denies env (unit test) |
| singleton | covered — bare `--allow-read` grants any path; exactly one granted root (unit test) |
| boundary | covered — root itself and child paths allowed, sibling `<root>-other` denied; path argument that is not text is left to the builtin's type check |
| out_of_bounds | covered — `..` escaping a scoped root refused; outside root refused; symlink inside root pointing out refused; dangling symlink outside target refused |
| type_mismatch | covered — a non-text path argument is not permission-checked and reaches the builtin's existing type error unchanged |
| numeric_boundary | N/A — capabilities and paths carry no numeric semantics |
| unicode | N/A — path scoping uses the same lexical resolver as `path.resolve`; no new text encoding is introduced |
| nesting_recursion | N/A — a sandbox is a flat set of grants; nested modules inherit the process sandbox (import tested) |
| duplicate_missing_keys | covered — repeated `--allow-read=<same path>` deduplicates; missing module refused under a scoped read (import test) |
| malformed_input | covered — unknown `--allow-*` flag, `--allow-read=`, `--allow-env=<path>` and known capability spellings after the file all refused; `--` separator passes arguments verbatim |
| resource_limit | covered — denied operations do not touch the filesystem (asserted the file was not created) or the network; archive write under `--allow-write` only packs supplied values and never reads a host file |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 853 passed, 0 failed |
| cargo test --test capability_test | 19 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-162" | pass — PREFLIGHT CLEAN (diff-based checks only; no build run) |

The preflight report-honesty line warns that 853 is below the 3850 total of a
prior full-suite run; 853 is the exact `cargo test --lib` count run in this
pass, and the full suite is deferred to CI.

## Invariants touched
- None. `files.*`, `network.*` and `import` behave exactly as before when no
  capability flag is given; `Value` and `Error` variants are unchanged
  (`PermissionError:` is a `Runtime` error message, catchable with `try`).

## Known gaps / follow-ups
- `rb vm` has no capability flags of its own: it takes a compiled `.rbc`, and
  the sandbox is installed only by `rb run`. The guard sits in `runtime::builtin`
  and the module loaders, so a sandbox installed around a VM run is enforced
  identically for builtins and imports (covered by the bytecode import test).
- The language has no environment-reading builtin yet, so `--allow-env` guards
  nothing, but it still engages the sandbox and a lone `--allow-env` denies
  files and network access (fail-closed; see above).
