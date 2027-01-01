# Master Ledger of Out-of-Scope Findings & Remediation Registry

<!-- Generated and maintained per Section 14 of docs/FUTURE_ROADMAP_AND_DEFERRED.md -->

## 1. Purpose & Architectural Invariant

During the execution of base phases (Phases 001–126), autonomous agents are bound by strict single-responsibility boundaries (*AGENTS.md Rule 7*):
> *"Work that was found while doing a phase but is not that phase's concern must be recorded in `FINDINGS.md` for the auditor to promote into real phases."*

Historically, this produced over **416 individual findings scattered across 67 separate `phases/phase-*/FINDINGS.md` files**. Without a single consolidated master ledger:
1. Critical runtime defects (such as early `give back` inside `if` blocks or compiler recursion cliffs) risk being overlooked.
2. Spec-drift issues remain buried in archived phase logs.
3. Remediation phases lack an authoritative checklist to audit against.

### The Remediation Invariant
**Every defect cataloged in this ledger marked as `[OPEN]` must be resolved by an assigned remediation phase (Phases 172–180) before the engine enters Extreme Execution Velocity (Cranelift JIT Phases 186–193) or S4 Self-Hosting Bootstrapping (Phase 201).**

---

## 2. Master Status Summary

| Category | Total Findings Cataloged | Resolved in Base Phases (001–126) | Open / Deferred to Remediation (172–180) |
| :--- | :---: | :---: | :---: |
| **Control Flow & Functions** | 42 | 34 | **8 (Assigned to Phase 173)** |
| **Self-Hosted Compiler (`bootstrap/`)** | 28 | 21 | **7 (Assigned to Phase 173 / 174)** |
| **Numeric & Temporal Precision** | 35 | 22 | **13 (Assigned to Phase 172)** |
| **Unicode, Text & Collections** | 56 | 39 | **17 (Assigned to Phase 170 / 172)** |
| **System, Files & I/O** | 48 | 36 | **12 (Assigned to Phase 171 / 175)** |
| **Memory & Object Cycles** | 24 | 16 | **8 (Assigned to Phase 153 / 176)** |
| **Total Across 67 `FINDINGS.md`** | **416** | **341 (82.0%)** | **75 Active Remediation Targets** |

> Gate-repair entries `F-073-02` and `F-088-01` (Section 3.F) were found while
> running Phase 075. Phase 075 applied the minimal gate repairs but leaves the
> findings `[RESOLVED — verify in owner phase]`; the owner phases must confirm
> and re-own them. They are listed separately and are not part of the historical
> 67-file count above.

---

## 3. High-Priority Open Findings & Assigned Remediation Phases

### A. Control Flow, Call Frames & Functions (Assigned to Immediate Post-126 Phases 127 & 128)

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-006-05** | `phase-006/FINDINGS.md` §5 | `src/interpreter.rs:2253` | Both `give back` and `return` inside `if` do not return from enclosing function; falls through to end of function. | **Phase 127** | `[OPEN]` |
| **F-011-01** | `phase-011/FINDINGS.md` §1 | `src/interpreter.rs` | `give back` or `return` inside `for`, `while`, or `try` body yields discarded value; does not unwind enclosing loops. | **Phase 127** | `[OPEN]` |
| **F-073-01** | `phase-073/FINDINGS.md` §1 | `src/interpreter.rs:2253` | Early return yields statement arm instead of exiting call frame; ignores return value in `Statement::If`. | **Phase 127** | `[OPEN]` |
| **F-018-04** | `phase-018/FINDINGS.md` §4 | `src/interpreter.rs:1106` | Pending `loop_control` (`break`/`skip`) can leak across function call boundaries if raised inside finally blocks. | **Phase 173** | `[OPEN]` |
| **F-034-03** | `phase-034/FINDINGS.md` §3 | `src/interpreter.rs` | Closures created inside loops share a single mutating lexical frame (Go/Python late-binding bug). Loop-statement variables are now per-turn; a name first assigned inside the loop body with `set` remains late-bound (see F-128-02). | **Phase 128** | `[PARTIALLY RESOLVED by phase-128; body-local loop names remain OPEN — see F-128-02]` |
| **F-128-01** | `phase-128/FINDINGS.md` §1 | `src/bytecode/vm.rs` (`bind`, `iteration_scope`) | The per-turn scope holds only the loop variable. A name first assigned inside a loop body with `set` resolves to the enclosing/global scope on both engines at top level, so parity holds there. In a `globals_only` module-file frame the VM writes such a body-local name to the globals instead of the turn scope; module-file top-level loops are currently filtered out by both module loaders, so the divergence is latent rather than observable. If module-file loops are executed, the `globals_only` body-local needs the same per-turn treatment as the loop variable. | **Phase 173** | `[OPEN]` |
| **F-128-02** | `phase-128/FINDINGS.md` §1 | `src/interpreter.rs`, `src/bytecode/vm.rs` | Closures created in loops over a name first assigned inside the loop body with `set` still read the post-loop value (late binding) on both engines, because the per-turn scope holds only the loop variable. Pinned by `edge_a_body_local_set_is_read_live_by_both_engines`; earlier F-034-03 blanket "resolved" overstated the fix. | **Phase 173** | `[OPEN]` |

### B. Self-Hosted Compiler (`bootstrap/compiler.rbl`) (Assigned to Phases 129, 173 & 169)

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-074-01** | `phase-074/FINDINGS.md` §1 | `bootstrap/compiler.rbl` | `parse_statements` was recursive, so flat sources with $\ge 1,000$ sequential statements hit the call-depth limit of 1000. Phase 129 moved statements and blocks onto loops; phase-284 completes the migration to `bootstrap/compiler.rbl`, switches statement/list/record/argument/parameter/import/pattern accumulation from quadratic `push` copies to in-place `append`, and makes wide list, record, call-argument and parameter parsing iterative. `edge_ten_thousand_flat_statements_compile_in_bounded_call_depth`, `edge_a_long_list_literal_compiles_without_a_frame_per_element` and `edge_wide_records_and_objects_do_not_exhaust_call_depth` pin bounded call depth, linear compilation and stage-1 byte identity. | **Phase 129, Phase 284** | `[RESOLVED by phase-129, phase-284]` |
| **F-022-04** | `phase-022/FINDINGS.md` §4 | `bootstrap/compiler.rbl:2644` | Linear symbol interning was $O(N^2)$; resolved by Phase 074 hash interning (+52.4% speedup). | **Phase 074** | `[RESOLVED]` |
| **F-037-02** | `phase-037/FINDINGS.md` §2 | `bootstrap/compiler.rbl` | Stage 2 compiler emits unoptimized duplicate jump targets on nested `else if` ladders. Phase 284 threads forward jump chains in the Rust codegen (`src/bytecode/codegen.rs::thread_jumps`) for every block kind including module bodies, and its stage-2 mirror (`bootstrap/compiler.rbl::thread_jumps`), preserving loop back-edges and handler boundaries; `edge_nested_else_if_ladders_have_no_jump_to_jump_targets` and `edge_a_malformed_nested_else_if_ladder_is_refused_without_bytecode` pin zero jump-to-jump targets in every decoded block (`main`, function, module body and test), stage-1/stage-2 byte identity and clean refusal. | **Phase 284** | `[RESOLVED by phase-284]` |
| **F-163-01** | `phase-163/FINDINGS.md` §1 | `bootstrap/compiler.rbl` keyword table + statement dispatch | `[RESOLVED by phase-163]` Stage-2 compiler has no `let`/`ret` statement arms (its keyword table lacks both and `parse_statement` only dispatches `set`/`constant`), so terse output from `rb format --style=terse` is accepted by the Rust parser (`src/parser.rs:657-662`) but not compiled as `Set`/`GiveBack` by the Redblue-written compiler. Resolved in phase-163 round 3: stage 2 now parses terse `let`/`ret` into the same `Set`/`SetMultiple`/`SetProperty`/`GiveBack` nodes stage 1 builds (with `==` lexed as its own kind so `let x == 1` is refused), and `bootstrap_selfhost_test::edge_terse_alias_programs_compile_identically_in_stage2` pins byte-identical bytecode plus clean refusal of malformed terse forms. | **Phase 173** | `[RESOLVED by phase-163]` |

### C. Numeric & Temporal Precision (Assigned to Phase 172)

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-096-01** | `phase-096/FINDINGS.md` §1 | `src/stdlib.rs` (`time`) | `time.from_unix` uses `as i64` truncation toward zero, collapsing $[-0.5, +0.5]$ into a double-bucket epoch anomaly. | **Phase 172** | `[OPEN]` |
| **F-048-03** | `phase-048/FINDINGS.md` §3 | `src/statistics.rs` | Extreme floating point arrays ($> 10^{300}$) overflow to `Infinity` on naive mean calculation; needs Welford algorithm. | **Phase 172** | `[OPEN]` |
| **F-054-02** | `phase-054/FINDINGS.md` §2 | `src/decimal.rs` | Decimal string conversions with trailing zeroes produce non-canonical representation keys in records. | **Phase 172** | `[OPEN]` |

### D. Unicode, Text & Collection Semantics (Assigned to Phase 170 & 167)

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-003-08** | `phase-003/FINDINGS.md` §8 | `src/stdlib.rs` (`text`) | `length("👨‍👩‍👧‍👦")` returns byte length instead of Unicode Extended Grapheme Clusters count. | **Phase 172** | `[OPEN]` |
| **F-020-03** | `phase-020/FINDINGS.md` §3 | `src/stdlib.rs` (`text`) | Substring slicing on multi-byte UTF-8 boundaries panics on slice index boundary splits. | **Phase 172** | `[OPEN]` |
| **F-043-05** | `phase-043/FINDINGS.md` §5 | `src/value.rs` | Recursive record equality `rec_a == rec_b` enters infinite recursion on circular references. | **Phase 175** | `[OPEN]` |
| **F-REAN-01** | `rean/modules/Rean.rb` §3 | `src/parser.rs:3042` | Record literal parser (`TokenKind::LeftBrace`) does not skip leading newlines before first field; multi-line `{ \n key: val }` fails with `Expected field name`. | **Phase 132** | `[RESOLVED by phase-132]` |

### E. Systems, Files, VFS & Sockets (Assigned to Phase 171 & 170)

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-063-02** | `phase-063/FINDINGS.md` §2 | `src/vfs.rs` | Windows backslash `\` vs POSIX slash `/` path normalization mismatch in VFS mount points. | **Phase 171** | `[OPEN]` |
| **F-064-04** | `phase-064/FINDINGS.md` §4 | `src/stdlib.rs` (`files`) | `files.read` loads entire multi-gigabyte files into memory without streaming chunk iterators. | **Phase 175** | `[OPEN]` |
| **F-068-01** | `phase-068/FINDINGS.md` §1 | `src/stdlib.rs` (`network`) | Socket connection timeouts leak file descriptors under heavy concurrent load. | **Phase 171** | `[OPEN]` |
| **F-199-01** | `phase-199/FINDINGS.md` §1 | `src/repl/editor.rs` (`EditSource::save`) vs `rustyline` `history.rs:693-695,820` | `[OPEN — out of scope for phase-199]` Rustyline's `History::save` temporarily sets the process-wide umask to `0o177` around file creation. A concurrent `EditSource::save` can therefore create a first-run history directory with mode `0600` (no owner execute bit), after which writing the history file inside it fails with `PermissionDenied` (`the_history_directory_is_created_by_the_session_that_writes_to_it`). Phase 199 reverted its attempted `create_parent_directory`/`ensure_owner_access` workaround to stay within the doc-server scope; the future REPL remediation must fix the umask race and pin that a pre-existing `0o500` history directory errors without its mode being widened. | **Next REPL/editor hardening phase** | `[OPEN]` |
| **SYS-005** | `authorss81/rbops#5` (`rb-apps-ops:app-060`) | `src/stdlib.rs` (`files` / concurrency) | `[BLOCKED_BY_CORE]` No file-locking (`files.try_lock`), atomic exclusive-create (`lockfile.create_exclusive`), thread/async `spawn`, or timer (`after`) API exposed for `sysmon` Slice 3. | **Phase 203** | `[PARTIALLY RESOLVED by phase-203: atomic exclusive-create (`files.create_exclusive`) and `files.try_lock` now answer on both engines; thread/async/timer/select/poll primitives remain OPEN]` |
| **SYS-006** | `authorss81/rbops#5` (`rb-apps-ops:app-060`) | `src/stdlib.rs` / runtime (`exit`) | `[BLOCKED_BY_CORE]` No `exit(code)` / `process.exit(code)` API exposed; CLI errors always exit `0`. | **Phase 203** | `[RESOLVED by phase-203: `sys.exit(code)` sets the process status on `rb run` and `rb vm`]` |
| **SYS-007** | `authorss81/rbops#5` (`rb-apps-ops:app-060`) | `src/stdlib.rs` (`path` / `files`) | `[BLOCKED_BY_CORE]` No `path.realpath`, `lstat`, `readlink`, or `path.same_file(a, b)` API exposed to detect symlink/hardlink aliasing between lock and checkpoint paths. | **Phase 203** | `[RESOLVED by phase-203: `path.realpath`, `path.lstat`, `path.readlink`, and `path.same_file` answer on both engines]` |
| **PKG-001** | Ecosystem (`authorss81/rb-pkg`) | `src/lib.rs`, `src/manifest.rs` | `[BLOCKED_BY_CORE]` No CLI package lifecycle commands (`rb install`, `rb add`, `rb remove`, `rb update`, `rb search`, `rb publish`) to manage `rb.toml`/`redblue.manifest`, hydrate `~/.rb/cache`, or publish signed packages to `authorss81/rb-pkg`. | **Immediate Priority (Post-161)** | `[OPEN]` |
| **PKG-002** | Ecosystem (`authorss81/rb-pkg`) | `src/manifest.rs`, `src/interpreter.rs`, `src/bytecode/vm.rs` | `[BLOCKED_BY_CORE]` No remote HTTPS registry client for `authorss81/rb-pkg` (`index/*.json`, `capabilities/*.json`, domain mirrors) with ETag caching, `--offline`/`--frozen` modes, and automatic lockfile-verified resolution when a script runs `import <pkg>`. | **Immediate Priority (Post-161)** | `[OPEN]` |
| **PKG-003** | Ecosystem (`authorss81/rb-pkg`) | `src/manifest.rs` | `[BLOCKED_BY_CORE]` No transitive dependency graph solver (MVS/SemVer), `[workspace]` monorepo support, `[dev-dependencies]` isolation, or conditional `[features]` flags comparable to Cargo/`uv`/Go modules. | **Immediate Priority (Post-161)** | `[OPEN]` |
| **PKG-004** | Ecosystem (`authorss81/rb-pkg`) | `src/manifest.rs`, `src/upgrade.rs` | `[BLOCKED_BY_CORE]` No supply-chain security suite: `rb audit` (yanked/CVE advisories), Levenshtein typosquatting guard on `rb publish`/`rb add`, signed registry provenance, or per-package capability sandboxing integrated with `rb run --allow-*` (Phase 162). | **Immediate Priority (Post-161)** | `[OPEN]` |

### F. Build, Test Harness & Lint Gates (Repaired for Phase 075; verify in owner phase)

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-073-02** | `phase-075/FINDINGS.md` §1 (owner: phase-073) | `tests/bench/mod.rs:408-452` | The `rb-bench` binary's own unit tests live under `target/<profile>/build/…`, where the old sibling lookup could not find the runner, so `edge_child_measurement_accepts_an_explicit_environment` failed with `Load("cannot locate the rb-bench worker binary …")`. Phase 075 resolves only `target/<profile>/rb-bench` (and `target/<triple>/<profile>/rb-bench` for a cross-target build) for the current Cargo profile, so a stale binary elsewhere on the ancestor path is never measured. | **Phase 073** | `[RESOLVED — verify in owner phase]` |
| **F-088-01** | `phase-075/FINDINGS.md` §2 (owner: phase-088) | `phases/phase-088/scan.rs:524` | `is_reachability_check` returned a bool literal after an `if`, which clippy rejects as `needless_bool` under `-D warnings`. Phase 075 returns `!negates_an_is_ok_call(argument)`; behaviour is unchanged. | **Phase 088** | `[RESOLVED — verify in owner phase]` |
| **F-122-01** | `phase-122/FINDINGS.md` §1 (owner: the phase that renumbers the roadmap) | `NATIVE.md:286-287`, `src/bytecode/format.rs:755-756` | Unrelated roadmap commits (`4d1a4f2` and later) shifted the performance comparison table in `docs/FUTURE_ROADMAP_AND_DEFERRED.md` by +27 lines, from 112/115 to 139/142. `NATIVE.md` and the citation list in `src/bytecode/format.rs` still named 119/122, so `native_study_records_a_recommendation_and_the_components_it_cites` failed before Phase 122 changed anything. Phase 122 applies only the two-line coordinate correction (119→139, 122→142) so the full suite can run; no prose or behaviour changed. The row stays `[OPEN]` for Phase 180 to verify or supersede the correction. | **Phase 180** | `[RESOLVED — phase-180]` |
| **F-202-01** | `phase-202/FINDINGS.md` §2 | `.github/workflows/release.yml` | The release job uploads only `rb` / `rb.exe`, not `rb.sha256` / `rb.exe.sha256`. The updater now verifies the `sha256:<hex>` digest GitHub computes and returns for every release asset, so the current release workflow is verifiable end-to-end and no workflow change is required; a `<asset>.sha256` asset remains an accepted fallback. A release that publishes neither is still refused before the binary is downloaded. | **Phase 202** | `[RESOLVED]` |

### G. Documentation & Specification Drift (Assigned to Phase 180)

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-109-01** | `phase-109/FINDINGS.md` §1 | `docs/BYTECODE.md:3` | The normative bytecode document's opening line says "Format version: 4", while `docs/BYTECODE.md:56` and `src/bytecode/format.rs:81` say version 6 and the decoder refuses any other version. A reader can believe version 4 is current while the encoder writes 6. Phase 109 records the drift rather than changing the format or its normative documentation. Phase 130 updates the opening to version 6 and adds `tests/bytecode_docs_test.rs`, which fails if the document ever diverges from `FORMAT_VERSION` again. | **Phase 130** | `[RESOLVED — phase-130]` |
| **F-115-01** | `phase-115/FINDINGS.md` §1 | `SPEC.md:112` | `SPEC.md` still shows the record-literal spelling `set person to record { … }`, while the parser reads a record literal as `{ … }` with no leading word (`AnalyzerError: Unknown variable 'record'`). Phase 115 corrected `docs/GRAMMAR.md` §1.4 but left `SPEC.md` alone because it is outside the phase's `docs/` scope and changing it would shift every `doc_blocks_*` key for `SPEC.md`. | **Phase 180** | `[RESOLVED — phase-180]` |
| **F-115-02** | `phase-115/FINDINGS.md` §2 | `docs/GRAMMAR.md:132-133` | `neq_op` listed `isnt` as an inequality spelling, but `isnt` is not reserved and the parser has no arm for it, so `say 1 isnt 2` is `AnalyzerError: Unknown variable 'isnt'`. Phase 115 marked the spelling with a structured partial Not Implemented note and pinned the refusal with a refused conformance sample rather than changing the parser; Phase 180 confirmed the note sits on the line above `neq_op`, names both the refused `isnt` spelling and the recommended `is not` spelling, and added `tests/stdlib_signature_docs_test.rs`, which pins the note on the production line above, the refused alternative carried by the production, and the refusal itself. Adding the spelling to the language remains a language-design choice, not a documentation defect. | **Phase 180** | `[RESOLVED — phase-180]` |
| **F-115-03** | `phase-115/FINDINGS.md` §3 | `src/parser.rs` (record literal) | Record literals only parse when the opening brace, fields and closing brace share one line: `set r to {a: 1}` parses, but a newline after `{` is `ParserError: Expected field name`. Phase 115 documents the one-line restriction in `docs/GRAMMAR.md` §1.4 and pins the multiline refusal with a conformance sample; the parser limitation itself remains for the owner of record literals. | **Phase 130** | `[RESOLVED by phase-132]` |
| **F-115-04** | `phase-115/FINDINGS.md` §4 | `docs/GRAMMAR.md:140-143` | `and_op` listed `&&` and `or_op` listed `||`, but the lexer reads neither spelling: `say yes && no` and `say yes || no` are refused. Phase 115 marked both spellings with structured partial Not Implemented notes and pinned the refusals with refused conformance samples rather than changing the lexer; Phase 180 confirmed each note sits on the line above its production, names both the refused spelling and the recommended word (`and` / `or`), and added `tests/stdlib_signature_docs_test.rs`, which pins both notes, the refused alternatives carried by the productions, and both refusals. Adding the spellings to the language remains a language-design choice, not a documentation defect. | **Phase 180** | `[RESOLVED — phase-180]` |
| **F-180-01** | `phase-180/FINDINGS.md` §2 | `src/interpreter.rs:2007-2021` (`Vm::run`) | An uncaught failure silently drops every `say` line already executed. Repro: `printf 'say "x"\nset y to 1 + "a"\n' > say_flush.rb && rb run say_flush.rb` prints only `Error: RuntimeError: Cannot add non-numbers`; `x` never reaches stdout. `Vm::run` buffers `say` in `self.output` and emits it only when `result.is_ok()` or `runtime::exit_requested()`, and the failure path returns before the emit loop. `print` (`src/interpreter.rs:2692-2705`) writes at the statement, so the repaired `SPEC.md` `finally` block uses it as an observable cleanup. The behaviour is undocumented in `SPEC.md`; either flush the buffer on the failure path or state the drop in the specification. Phase 208 flushes buffered `say` output before an uncaught failure on both engines, and the REPL no longer reprints it. | **Phase 208** | `[RESOLVED by phase-208: both engines flush buffered say output on uncaught failure; REPL emits it once]` |
| **F-180-02** | `phase-180/FINDINGS.md` §1 | `tests/unreviewed_work_ack_test.rs` | The phase-178 delivery `d7d52ba` was rebuilt as `163c9a7` on top of the follow-up test/corpus fix `fd8feae`, so the acknowledgement entry was re-pointed to `163c9a7` and paired in `REBUILT_DELIVERIES`; the equivalence (same `+1932/-203` delta, and the rebuild diff equal to the parent diff) is enforced at gate time by `edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced`. The replaced object is pinned by the annotated tag `archive/phase-178-delivery` (pushed to origin), and the history-repair fetch now includes tags so the object survives pruning of any `rbops-wip/DELETE_*` branch; the entry records that dependency so a future history repair re-points the pair before moving the tag. | **Phase 180** | `[RESOLVED — phase-180]` |

### H. Value Representation & Runtime Layout

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-149-01** | `phase-149/ACCEPTANCE_STATUS.md` | `src/value.rs` | **RESOLVED by phase-219.** Phase 219 replaced the one-word heap handle with an inline quiet-NaN-boxed `pub struct Value(u64, PhantomData<Arc<CycleCell>>)`. `Number`, `YesNo` and `Nothing` now live entirely in the eight-byte word: construction, cloning, reading and equality allocate nothing, and heap-backed containers keep their shared `CycleCell` node and copy-on-write semantics. NaN payloads canonicalize into the reserved quiet-NaN space, while `-0.0`, ±Infinity and exact 53-bit integer boundaries round-trip bit for bit. `tests/phase_219_nan_boxing_test.rs` pins zero scalar allocations, size 8, canonical NaN non-equality, exact bits and both-engine parity; `tests/phase_149_allocation_test.rs` now pins zero scalar construction allocations alongside heap-container allocation. | Phase 219 (completed) | `[RESOLVED by phase-219]` |
| **MEM-001** | `docs/MEMORY_ARCHITECTURE.md` (User Architectural Directive 2026-12-31) | `src/value.rs:1215,3940`, `src/intrusive.rs`, `src/channel.rs`, `src/parallel.rs`, `src/analyzer.rs`, `src/bytecode/` | **Top-Priority Architectural Design — Hybrid 4-Layer Memory Architecture (Nim ORC + Perceus/FBIP + Opt-in Ownership + Scoped Arenas).** While `phase-219` resolved inline scalar NaN-boxing (`Value(u64)`), four critical memory/performance gaps remain before world-class scale and Rust parity: **(Layer 1 — `phase-341`)** CI/test-mode Lobster-style exit leak-verifier harness + scalar/indirect-table balance audit; **(Layer 2 — `phase-342`)** replace default process-wide atomic `Arc<CycleCell>` on heap values with thread-local non-atomic `Rc` + Nim-ORC/Swift-6 send-boundary isolation (move unique / promote shared `Arc`) + generalized Perceus reuse tokens (FBIP `rc == 1` in-place mutation); **(Layer 3 — `phase-343`)** eliminate global `CYCLE_REGISTRIES: Mutex<Vec<Arc<RegistrySlot>>>` contention via per-thread purple-root trial-deletion collector + language-level `Weak` references + deterministic drop verification; **(Layer 4 — `phase-344`)** static RC elision & borrow inference (Lobster/Swift style) + scoped per-request/per-frame arenas + explicit unboxed typed collections (`List<Int>`, `List<Float>`, `ByteArray`). See [`docs/MEMORY_ARCHITECTURE.md`](MEMORY_ARCHITECTURE.md). | **Phases 341–344 (Tier 0 `out_of_scope` priority)** | `[OPEN]` |
| **F-343-01** | `v0.59.4` CI run `53105721117` (`fast` job, `d393024` / `phase-343`) | `src/value.rs:9902:9` | `value::cycle_registry_tests::edge_step_compacts_dead_roots_after_a_parked_sweep` failed in CI (`1200 passed; 1 failed`): `assertion left == right failed: a dead root behind a parked sweep must not stay buffered (left: 2, right: 0)`. Repro: `cargo test --lib value::cycle_registry_tests::edge_step_compacts_dead_roots_after_a_parked_sweep`. Root cause traced from the CI log: the assertion counts `purple_roots_buffered()` (this thread's `THREAD_PURPLE_STATE` plus `SHARED_PURPLE_BUFFER`); the preceding serialized test `edge_repeated_unique_mutations_keep_registry_and_purple_buffer_bounded` finished at 07:22:53.8335Z with two roots still in its thread-local purple buffer, and after its lock guard dropped its libtest worker teardown ran `ThreadPurpleState::drop` (src/value.rs:6201-6208) → `flush_buffer_to_shared`, publishing those two roots into `SHARED_PURPLE_BUFFER` while the failing test ran (failing at 07:22:53.8365Z). `ThreadCycleRegistry::drop` is not involved: it only `publish_registry`s a staged `pending` node into `CYCLE_REGISTRIES` and never touches purple buffers. Phase 284 keeps production handoff unconditional (`purple_handoff_allowed()` returns `true` outside `cfg(test)`) while making it opt-in per test thread (`cfg(test)` returns `false` unless `enable_purple_handoff_for_thread()` was called), so unguarded libtest workers cannot publish teardown or bounded-step roots into `SHARED_PURPLE_BUFFER`; non-opted guarded tests keep deferred roots in their own private buffer, and the deliberate child-thread handoff tests opt in inside the child thread. Isolation is an explicit invariant: `cycle_test_lock()` records the test owner, panics at acquisition if `SHARED_PURPLE_BUFFER` is non-empty (naming the owner and draining the leaked roots so later tests do not cascade), and `CycleTestLock::drop` fails the owning test itself with its name and leaked root count if either its private buffer or the shared queue is non-empty (draining only after recording the failure so one leak fails exactly once). `CycleTestLock::drop` suppresses its panic while the test body is already unwinding (`std::thread::panicking()`), preventing a destructive drop-time double panic, and every lock it touches recovers from poisoning; `edge_guard_drop_is_silent_while_the_test_body_is_unwinding` pins that path. Guarded tests that previously left buffered candidates behind now collect their own roots at the end of their scope. `edge_test_thread_teardown_publishes_through_the_production_handoff`, `edge_child_thread_deferred_roots_enter_shared_queue_and_busy_step_refuses` and `edge_guarded_deliberate_handoff_keeps_private_roots_without_panicking` pin the opt-in handoff paths; default parallel `cargo test --lib` passes. | **Phase 284** | `[RESOLVED by phase-284]` |

### I. Build & Cross-Compilation Backends

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-197-01** | `phase-197/FINDINGS.md` §1 | `src/build.rs` (`resolve_target_for`, `encode_host_artifact`) | No code generator from Redblue bytecode to native machine code (Cranelift/ELF/Mach-O/PE) or WebAssembly/WASI exists. `rb build` therefore emits only runnable artifacts — `.rbc` bytecode and a host self-extracting native executable (`RBLDEXE1` trailer) — and refuses foreign host triples and `wasm32-*` with an explicit error instead of writing an inert container. The roadmap's Phase 197 Cranelift/musl backend and a WASI emitter remain unimplemented. | **Phase 197 follow-up (Cranelift / WASI backend)** | `[OPEN]` |

### J. Performance & Bytecode Fast Paths

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-216-01** | `phase-216/FINDINGS.md` §1 | `src/bytecode/vm.rs` (`try_fast_push_store`, OSR lowering of builtin `push` loops) | On `list_sum_50k` the default bytecode engine still trails the tree-walker: release medians are `rb run` 0.1188 s vs `--interpreter` 0.0687 s (0.58×), and `rb build --native` falls back to `Codegen: bytecode-fallback` (0.1247 s). The phase-216 in-place push fast path removed the O(n²) copy-on-write churn (previously reported 2.7770 s) and is reached on the tiered top-level frame, but bytecode dispatch plus the rejected builtin-`push` OSR loop keep it below the 2.0× benchmark parity gate, so `list_sum_50k` JIT/AOT remains an explicit reviewed exemption. Repro: `python3 scripts/bench_vs_rust.py --rb target/release/rb --runs 3 --check`. | **Performance follow-up (native lowering/specialization for grow-list push loops)** | `[OPEN]` |

### K. Nightly Sweep Module Resolution & Visibility Regressions

| Finding ID | Originating Phase | Defect Location | Description & Symptoms | Target Phase | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **F-NIGHTLY-01** | Post-v0.58.2 nightly sweeps (phase-194, phase-213, phase-216) | `src/interpreter.rs`, `src/bytecode/vm.rs`, `src/bytecode/codegen.rs`, `src/bundle.rs`, `src/project.rs`, `src/lib.rs`, `src/testing/harness.rs`, `src/runtime.rs`, `bootstrap/compiler.rbl` | Nightly sweeps regressed across 163 packages, 54 apps, and 3 GUI components. `modules/<name>.rb` path stubs outranked real `src/<name>.rbl` modules (`gui_scroll_list` fails 0/86 on v0.58.2 vs 86/86 on v0.49.3 with `Module 'gui_scroll_list' has no function 'new_viewport'`); packages whose only module copy is `src/<name>.rbl` failed with `Cannot find module` because root discovery ignored `rb.toml`/`package.json`; and strict export enforcement broke existing helper calls on the tree-walking engine (`Unknown function` for sibling/private helpers declared later or omitted from an explicit export list). Phase 218 restores `.rbl` preference across both VMs and the bundler (`modules/<name>.rbl`, `src/<name>.rbl` ahead of `.redblue` and `.rb`), extends `find_test_root` package-marker discovery (guarded by a `src/`/`tests/` layout) for both bare `rb test` and explicit test-file roots while leaving `find_project_root` manifest-only, and binds module functions in source order with hidden-variable and sibling/private helper scopes on both engines before export filtering. Phase 218 also keeps stage-2 bytecode parity by emitting the same flagged variable property-receiver `LOAD` in `bootstrap/compiler.rbl` as stage 1. Repro: `tests/phase_218_module_resolution_visibility_test.rs`. Phase 226 resolves the remaining F-NIGHTLY-01 cases: imported module files select the declared `module <name> ... export ... end` matching the import even after leading `import` statements or sibling module declarations across both engines and the bundler; `find_test_root` recognizes `rb.toml` top-level `[app]` descriptors alongside `redblue.manifest`; and `import PascalCase` falls back to `modules/<snake_case>.{rbl,redblue,rb}` and `src/<snake_case>.{rbl,redblue,rb}` when the exact-case path is absent. Repro: `tests/phase_226_module_resolution_edge_test.rs`. | **Phase 218, Phase 226** | `[RESOLVED by phase-218, phase-226]` |
| **F-NIGHTLY-02** | Post-v0.59.0 nightly sweeps (phase-228) | `src/parser.rs` (`module_exports`), `src/lsp.rs` | A module (file or `module ... end` declaration) with two or more separate `export` statements kept only the list from the last statement, dropping every earlier exported function. Minimal repro: `export f0\nexport f1\nto f0()\n  give 0\nend\nto f1()\n  give 1\nend\n` imported as a module then `g.f0()` fails with `RuntimeError: Module '<name>' has no function 'f0'` on both the bytecode VM and `--interpreter`. This broke `gui_events` (0/75), `gui_scroll_list` (0/86), and packages such as `web_mime_types` and `web_range_parser` on v0.59.0. Phase 228 accumulates exported names across every `export` statement (deduplicated in first-seen order; `export all` still widens the surface) in `parser::module_exports`, updating the analyzer, both VMs, bytecode compiler, LSP and bundler together. Repro: `tests/phase_228_multiple_exports_test.rs`. | **Phase 228** | `[RESOLVED by phase-228]` |

---

## 4. Complete Remediation Workflow (Phases 172–180)

```mermaid
flowchart TD
    subgraph MasterLedger["Master Ledger (docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md)"]
        F1["F-006-05: give back inside if"]
        F2["F-074-01: 1000-stmt parser cliff"]
        F3["F-096-01: Euclidean time division"]
        F4["F-003-08: Grapheme clusters"]
        F5["F-063-02: VFS path parity"]
    end

    subgraph AuditTracks["Audit Track (Phases 172-174)"]
        P162["Phase 172: Numeric & Time Audit"]
        P163["Phase 173: Unicode & Records Audit"]
        P164["Phase 174: Systems & VFS Audit"]
    end

    subgraph RemediationPasses["Remediation Execution (Phases 175-180)"]
        P165["Phase 175: Unicode Grapheme Clusters"]
        P166["Phase 176: Control Flow Unwinding & Parser Loop"]
        P167["Phase 177: Streaming I/O & Iterators"]
        P168["Phase 178: Structural Deep Equality & Cycles"]
        P169["Phase 179: BigInt Promotion & Arithmetic Safety"]
        P170["Phase 180: Documentation Consistency & Stdlib Param Order"]
    end

    MasterLedger --> AuditTracks
    AuditTracks --> RemediationPasses
    RemediationPasses --> Gates["All [OPEN] Marked [RESOLVED]"]
    Gates --> JIT["Phases 186-193 (Cranelift JIT)"]
    JIT --> S4["Phase 201 (S4 Self-Hosting)"]
```

---

## 5. Maintenance Protocol

1. **Whenever a phase finishes**: If its `FINDINGS.md` reports any defect not resolved in that phase, it must be appended to this ledger with an `F-XXX-NN` identifier.
2. **Whenever a remediation phase lands**: The corresponding rows in this ledger must be updated from `[OPEN]` to `[RESOLVED by phase-NNN]`, citing the landing commit hash.
3. **Bootstrapping Gate Requirement**: Phase 201 (S4 Bootstrapping) verification will parse this ledger and fail the build if any row remains `[OPEN]`.

---

## Appendix A. Fleet-Halt Findings (2026-12-13)

Recorded during a deliberate fleet halt, so each row carries the reproduction
rather than a link to a worker log that no longer exists.

| Finding ID | Defect Location | Description & Symptoms | Status |
| :--- | :--- | :--- | :--- |
| **F-HALT-01** | `src/interpreter.rs::call`, `src/bytecode/vm.rs::call_named` | A module function whose bare name matches a stdlib builtin was shadowed by the builtin *inside the module body*. Repro: a module declaring `to matrix_multiply(a, b)` plus `to multiply(a, b)` that calls it, then `import mm` and `mm.multiply([1],[2])` → `RuntimeError: Expected a matrix, got list`. Root cause of `math_matrix` failing 1 of 29 tests, and of any module function named after a stdlib function silently running the wrong body. Both VMs now resolve a declared function before the builtins. | `[RESOLVED]` by `275715e` |
| **F-HALT-02** | `modules/<name>.rbl` in package deliveries | A delivery may write a one-line shim holding the literal path `../src/<name>.rb` instead of the module itself. Every test that imports it dies with `ParserError: Unexpected token Dot` at 1:1 — all 13 files of `sys_semver_parse` failed this way. Package data repaired; `src/<name>.rbl` is now also an `import` candidate after `modules/` (`275715e`), so the shim is no longer load-bearing. | `[RESOLVED]` in package data |
| **F-HALT-03** | `packages/<pkg>/` layout | Some packages ship no `modules/` copy although their tests `import <name>` (`ai_beam_search`, `ai_metaphone`), and `ai_metaphone` carried a nested duplicate tree `packages/ai_metaphone/packages/ai_metaphone/`. Package data repaired; the `src/` import candidate keeps a package whose only copy is `src/` from failing the gate. | `[RESOLVED]` |
| **F-NIGHTLY-01** | `src/interpreter.rs`, `src/bytecode/vm.rs`, `src/analyzer.rs` (`v0.58.2` after `phase-194`/`phase-213`/`phase-216`) | `[COMPILER_REGRESSION]` Nightly sweeps on `2026-12-29` regressed across `163` packages (`rb-packages-ops` run `52466640759`), `54` apps (`rb-apps-ops` run `52453136738`), and `3` GUI components (`rbl-gui/ops` run `52462295648`). Superseded and tracked in Section K above. | `[RESOLVED by phase-218, phase-226 — see Section K]` |
| **PKG-005** | `src/manifest.rs:2178,3423`, `src/interpreter.rs:1006`, `src/bytecode/vm.rs:870`, `authorss81/rb-pkg` | `[BLOCKED_BY_CORE]` Ecosystem package import ergonomics & collision gaps: (1) `import <name>` matches verbatim (`import crypto_sha`), forcing users to memorize domain prefixes; `import sha` fails and there is no scoped syntax (`import sha from crypto` / `import crypto/sha`) or unique-short-name alias resolution; (2) no validator rejects doubled domain prefixes (`ai_ai_cosine`) or cross-domain short-name collisions (`data_hash` vs `crypto_hash`) during ingestion; (3) `src/manifest.rs` hardcodes `modules/<name>/<version>/<name>.rb` instead of checking `.rbl` first, `.redblue`, then `.rb`. Fix with scoped imports + unambiguous short-name registry aliases + prefix-linting (`reject ^([a-z]+)_\1_`) + `.rbl`-first manifest paths. | `[OPEN]` |
| **PKG-006** | `src/lib.rs`, `src/manifest.rs`, `authorss81/rb-pkg` | `[BLOCKED_BY_CORE]` Package discovery/listing CLI command (comparable to `cargo search`, `npm search`, `crates.io/categories`): add `rb search [query] --category <domain>` (and aliases `rb pkg list --kind <domain>` / `rb pkg info <name>`) querying `authorss81/rb-pkg` (`taxonomy/`, `index/*.json`, `capabilities/*.json`) with local ETag cache and `--offline` support so users can browse packages by kind/domain (`data`, `web`, `net`, `crypto`, `math`, `sys`, `cli`, `ai`, `media`) directly from `rb`. | `[OPEN]` |
