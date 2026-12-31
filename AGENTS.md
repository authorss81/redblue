# AGENTS.md - Redblue Programming Language

> **New session? Read [`SESSION_RUNBOOK.md`](SESSION_RUNBOOK.md) first.** It documents the
> exact working environment, verified commands, Redblue syntax gotchas, repo/registry/phase
> layouts, the in-flight 50-package + 2-app + 2-GUI task, and every token-wasting problem
> already solved so you do not repeat the search.

Instructions for agentic coding agents working on the Redblue project.

## Project Overview

**Redblue** is a programming language designed to be as readable as plain English.

- **Language Syntax**: Plain English, e.g., `if count is greater than 10 then say "Hello"`
- **File Extension**: `.rbl` (canonical, unambiguous; `.redblue` and legacy `.rb` also remain supported by `rb`)
- **Implementation**: Rust
- **Binary**: `rb` (run with `cargo run --bin rb`)

## Build Commands

```bash
# Build and run tests
cargo build && cargo test

# Run in release mode
cargo build --release

# Run the CLI (binary named 'rb')
cargo run --bin rb -- [args]

# Run a Redblue file
cargo run --bin rb -- run hello.rb

# Run tests
cargo test

# Run specific test by name
cargo test test_name

# Run with output
cargo test -- --nocapture

# Run doc tests
cargo test --doc

# Format and lint
cargo fmt && cargo clippy

# Full check
cargo check --all-targets
```

## Code Style Guidelines

### Rust Code

1. **Indentation**: 4 spaces (no tabs)
2. **Line Length**: Max 100 characters
3. **Naming Conventions**:
   - Types/Structs: `PascalCase` (e.g., `TokenKind`, `Parser`)
   - Functions/Methods: `snake_case` (e.g., `parse_expression`)
   - Variables: `snake_case` (e.g., `current_token`)
   - Constants: `SCREAMING_SNAKE_CASE` (e.g., `MAX_BUFFER_SIZE`)
   - Modules: `snake_case` (e.g., `lexer.rs`, `parser.rs`)

4. **Imports**: Group by std, external, local (blank line between):
   ```rust
   use std::collections::HashMap;
   
   use crate::error::{Error, Result};
   use crate::lexer::Lexer;
   ```

5. **Error Handling**:
   - Use `Result<T, Error>` for fallible operations
   - Propagate errors with `?` operator
   - Never silently ignore errors with `_`

6. **Documentation**: Document public functions with `///`

## Architecture

### Compiler Pipeline
```
Source (.rb) → Lexer → Parser → Analyzer → VM → Output
```

### Source Structure

```
src/
├── lib.rs           # Main library entry
├── main.rs          # CLI entry point
├── error.rs         # Error types (Lexer, Parser, Analyzer, Runtime, Io)
├── value.rs         # Runtime values (Value enum)
├── lexer.rs         # Tokenizer (TokenKind enum)
├── parser.rs        # AST builder
├── analyzer.rs      # Semantic analysis
├── interpreter.rs  # Tree-walking interpreter (the bytecode VM lives in bytecode/)
├── stdlib.rs        # Standard library (builtins function)
├── formatter.rs     # Code formatter
├── linter.rs        # Code linter
├── repl/            # REPL implementation
└── testing/         # Test harness (harness, runner, assertions, reporter)
```

## Adding New Features

### New Keyword
1. Add to `lexer.rs` → `TokenKind` enum
2. Handle in `parser.rs` → `parse_statement()` or `parse_expression()`
3. Add tests

### Standard Library Function
1. Add to `src/stdlib.rs` → `builtins()` function
2. Implement in `interpreter.rs` → `call_builtin()`
3. Add tests

### New Statement Type
1. Add variant to `parser.rs` → `Statement` enum
2. Implement `parse_*()` method
3. Handle in `interpreter.rs` → `execute_statement()`

## Testing

Custom test harness in `src/testing/`. Test files: `.rs` (ending in `_test.rs`) or `.rb`.

### Built-in Test Syntax
```redblue
test "my test"
    set result to 2 + 3
    expect result to be 5
end
```

### Formatter (rbfmt)
```bash
rb format <file>           # Format a file
rb format --check <file>   # Check if file needs formatting
```

### Linter (rblint)
```bash
rb lint <file>            # Lint a file
```

Detects: unused variables, style issues

### Standard Library (Implemented)

#### Files Module
```redblue
files.read("path")     // Read entire file as text
files.write("path", "content")  // Write content to file
files.append("path", "content") // Append to file
files.exists("path")    // Check if file exists
files.lines("path")    // Read file as list of lines
files.delete("path")   // Delete a file
files.copy("from", "to")   // Copy file
files.rename("from", "to") // Rename/move file
```

#### Time Module
```redblue
time.now()             // Get current time as record
time.sleep(seconds)    // Sleep for given seconds
time.format(timestamp, "format")  // Format Unix timestamp
time.unix("YYYY-MM-DD HH:MM:SS")  // Parse date string to Unix timestamp
```

#### Formats Module (JSON/CSV)
```redblue
json.parse("{\"key\": \"value\"}")  // Parse JSON string to record
json.stringify(value)               // Convert value to JSON string
csv.parse("a,b,c\n1,2,3")          // Parse CSV to list of lists
```

#### Network Module
```redblue
network.get("url")     // HTTP GET request
network.post("url", "body")  // HTTP POST request
```

#### Module System
```redblue
import MathUtils                    // Import module
import files, network as net         // Multiple imports with alias

MathUtils.circle_area(5)             // Use module functions
net.get("https://api.example.com")   // Using alias
```

#### Math Functions
```redblue
PI, E                    // Constants
abs(x), floor(x), ceil(x)
round(x), sqrt(x), pow(x, y)
sin(x), cos(x), tan(x)
log(x), exp(x)
```

#### Text Functions
```redblue
uppercase("text"), lowercase("text"), trim("text")
split("text", by), join(list, by)
contains("text", sub), starts_with("text", prefix)
replace("text", from, to)
```

## Performance & Optimization Protocol

Whenever a phase implements a compiler optimization, VM enhancement, or execution speedup:
1. **Back-to-Back Same-Machine Control**: Measure wall-clock execution before and after the change on the exact same machine to eliminate runner hardware variance.
2. **Bytecode / Mathematical Fixed Point**: Verify that compiler optimizations produce byte-identical bytecode (`cmp stage1.rbc stage2.rbc == identical`) and runtime optimizations preserve exact mathematical answers.
3. **Mandatory Documentation**: Append the verified numbers, hardware profile, and speedup multiplier to [`docs/PERFORMANCE_HISTORY.md`](docs/PERFORMANCE_HISTORY.md).

## Local Execution Speed Discipline

This workspace runs on constrained hardware. Full builds, the bootstrap corpus,
and `cargo test --all-targets` belong to CI, not to the local loop.

1. **Check, don't build.** `cargo check --lib` is the default compile check after a batch of edits. Do not run `cargo build` or a release build unless the phase explicitly requires the binary.
2. **Target the test.** Use `cargo test --lib <module>` or `cargo test --test <file> <name>` for the changed area. A full local suite run duplicates CI and can take longer than the phase itself.
3. **No local corpus runs.** `bootstrap_selfhost_test`, `bootstrap_ship_test`, and differential corpus suites are CI-only unless the phase is about those tests.
4. **Never repeat an unchanged command.** Same tree plus same flags gives the same result. Read the previous output instead of paying the compile cost twice.
5. **CI is the authority.** Local checks shorten the feedback loop; the gate on the pushed commit is what proves the work.

### Fleet-wide workflow changes

`scripts/sync_ecosystem_repos.py` is the only source for `worker.yml` and
`ops-core/*`. When a workflow or ops-core fix lands, regenerate and push it to
every ops repo in the roster: all nine `rb-pkg-*` orgs, `rb-apps-org/ops`,
`rb-lean/rean-ops`, `authorss81/rb-ide-ops`, `authorss81/rbos-ops`, and the
`authorss81` fallback ops repos. Include suspended orgs so the fix is already
there when access returns, and read the file back from each repo to confirm.

## Out-of-Scope Findings & Defect Protocol

Whenever an agent identifies an engine bug or spec-drift defect outside its assigned phase scope:
1. **Never Hack Unprompted Fixes**: Do not attempt an out-of-scope fix that violates the phase's single responsibility.
2. **Phase Report**: Document the finding with an executable reproduction snippet in `phases/phase-XXX/FINDINGS.md`.
3. **Master Ledger**: Append the finding to [`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`](docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md) with status `[OPEN]` so it is automatically queued at Tier `0` (`out_of_scope`) in `rbops` (strict priority order: **Nightly Regressions > Out-of-Scope Ledger > Normal Phases**).

> **Approved Memory Architecture (`MEM-001`):** See [`docs/MEMORY_ARCHITECTURE.md`](docs/MEMORY_ARCHITECTURE.md) for the **Hybrid 4-Layer Architecture (Nim ORC + Perceus/FBIP + Opt-in Ownership + Scoped Arenas)** prioritized as `phase-341..344`. Never re-introduce global `Arc` contention on scalars or unverified cycle leaks.

## Ecosystem Repositories Standing Directive (Phase 130 & Staged Spin-Up)

When Phase 130 lands on `main`, the ecosystem expands beyond the core compiler into **paired repositories (Code Targets + Dedicated Ops Orchestrators)** to maintain gate security, 24/7 CI concurrency, and clean git histories:

### Wave 1: Immediate Spin-Up at Phase 130 Landing (6 Repositories / 3 Paired Tracks)
1. **OS Track**: `authorss81/rbos` (kernel & desktop) + `authorss81/rbos-ops` (autonomous pipeline & QEMU runner).
   - **Delivery Architecture**: Delivered via a strict 6-layer bottom-up dependency pipeline:
     1. Bare-metal multiboot stub, GDT, IDT & serial console.
     2. Physical frame allocator, 4KB virtual paging & per-fiber bump arenas.
     3. Preemptive fiber scheduler, Task Control Blocks (TCB) & timer interrupts.
     4. VirtIO hardware drivers (Block disk, Net Ethernet, Input keyboard/mouse, GPU display).
     5. Virtual File System (VFS), RAMFS, TarFS & SimpleFS.
     6. Userland shell (`init`, `sh`) & framebuffer desktop window manager.
   - **Verification**: Fully verified in headless CI via `qemu-system-x86_64` with automated serial console assertions.
2. **Apps & Production Backends Track (10 Domain Sectors)**: `rb-apps-org/apps` + `rb-apps-org/ops` (scalable across 10 specialized domain application sectors). Focuses on full-scale, working open-source applications and production servers ported natively into pure Redblue:
   - **Sectors 1–4 (Backends & Infrastructure)**:
     - `apps-web`: Production REST API frameworks & backends (Express / FastAPI ports).
     - `apps-db`: In-memory caching & storage engines (Redis-compatible RESP server, embedded KV/SQLite ports).
     - `apps-net`: Network infrastructure (HTTP/WebSocket reverse proxy, load balancer, API gateway).
     - `apps-auth`: Identity & security microservices (JWT/OAuth2 auth daemon, encrypted vault).
   - **Sectors 5–7 (Terminal & Desktop Power Tools)**:
     - `apps-tui`: Terminal productivity tools (Terminal Git client like `lazygit`, terminal file manager like `yazi`).
     - `apps-sys`: Real-time system & resource monitors (`htop` / `btop` ports).
     - `apps-office`: Practical computation engines (Terminal/WASM spreadsheet with formula engine, vector canvas).
   - **Sectors 8–10 (Developer, Media & Local AI)**:
     - `apps-dev`: Developer tooling & generators (Static site generator like Hugo/Zola, markdown documentation IDE).
     - `apps-media`: Creative workstations (Audio synthesizer/tracker, 2D canvas & pixel art editor).
     - `apps-ai`: Local inference & workflow tools (Prompt studio, local vector search & RAG engine).
   - **Phase Slicing Strategy**:
     - Standard utility apps: **1 Phase per App** (~90 minutes).
     - Complex production backends & flagship apps: **3 staged phases** (Slice 1: Headless Protocol & Data Model; Slice 2: Network & Concurrent I/O; Slice 3: CLI, Configuration & End-to-End Verification).
   - **Execution Models**: TUI (terminal box-drawing via Phase 142 `tui`), WebAssembly (zero-install in-browser), and standalone single-file executables via `rb bundle`.
3. **Package Track**: `authorss81/rb-pkg` (package index & registry) + `authorss81/rb-pkg-ops` (package ingestion & crypto verification).
   - **Bootstrap & Velocity Philosophy**: Go, Rust, and Zig bootstrapped their entire ecosystems by porting battle-tested C, Python, and JavaScript/TypeScript libraries into pure native code. Autonomous package workers must **strictly prioritize porting proven open-source packages** (MIT, Apache-2.0, BSD, ISC) over inventing algorithms from scratch. This guarantees 10× faster package generation, rock-solid production reliability, immediate API familiarity, and verified test parity.
   - **Security & Ergonomics**: Human-friendly imports (`import sqlite`), backed by automated Blake3/SHA-256 cryptographic subresource integrity in `rb.lock`, signed registry provenance, and Levenshtein typosquatting protection.
4. **Formal Math & Proof Track**: `rb-lean/rean` (Lean 4 $\leftrightarrow$ Redblue Plain-English Mathematical Bridge) + `rb-lean/rean-ops`.
   - **Status**: **[PAUSED / STOPPED]** — Workflows disabled, `phases/.stop` + `locked: true` set, and `0` API keys allocated so it does not waste runners or OpenCode quota on theorem translations.

### Wave 2: Staged Tooling & GUI Spin-Up at Dogfooding Milestone
5. **Tooling & IDE Track**: `authorss81/rb-ide` + `authorss81/rb-ide-ops` (or dedicated `rbl-ide` org)
   - **Scope**: Dedicated Language Server Protocol (`rb lsp` daemon & JSON-RPC transport), VS Code extension backend, Debug Adapter Protocol (DAP), code formatting protocol (`rb format`), linter integration (`rb lint`), syntax highlighting grammars (TextMate / Tree-sitter), and editor integrations (VS Code, Neovim, JetBrains).
   - **Spin-Up Timing**: Initiated at **Milestone 1.5** (midway, once `rb-pkg` establishes the package manifest schema and `rb-apps` ships its first 3 dogfooding apps, or at Core Phase 145), decoupling editor server maintenance completely from compiler core development.
6. **GUI Components Track**: `rb-gui` + `rb-gui-ops` (in its own dedicated org, e.g., `rbl-gui`)
   - **Scope & Execution Mandate**: Start `rb-gui-ops` with pure-`.rbl` layout/widget/canvas/TUI components (flexbox/grid layout, state/reactivity, styling/themes, event dispatch, plus `rbos` framebuffer / WASM targets), and log any missing native runtime primitives (windowing, GPU, native input/FFI) to [`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`](docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md) (`[BLOCKED_BY_CORE]`) for `rbops` to implement first.

### Orchestrator Operating Standards Across All Paired Tracks:
- **20-Way Parallel Concurrency (Strict Cap at 18 AI Workers per Org / 2 Reserved CI Slots)**: Autonomous isolated-target tracks (`rb-pkg`, `rb-apps`, `rb-os`, `rb-ide`, `rb-gui`) each get their own dedicated organization and operate up to **18 AI workers** simultaneously (+ **2 reserved runner slots** for nightly sweeps, PR validation, and QEMU/CI checks) using decentralized atomic Git lease locking in `authorss81/rb-pkg/leases/`. **`rbos`** (7,230+ phases) should run in its own dedicated org at 18 workers (keeping subsystem/driver/sim edits scoped so `Makefile`/`kernel/` conflicts stay minimal and `make iso` + QEMU gates stay green). **`rbops`** (compiler core) must stay at **1–3 workers** rather than 18 because compiler phases edit shared `src/` files and depend sequentially on earlier phases. A dedicated `smoke_parallel.yml` workflow verifies race-free concurrent execution.
- **Zero-Token 100k Scaling & Capability Concept Locks**: Autonomous auditors never ingest 100,000 package descriptions into LLM prompts. Auditors check client-side static taxonomies against $O(1)$ HTTP lookups of `authorss81/rb-pkg/capabilities/<concept_id>.json`. The LLM is invoked only for single candidate concept synthesis.
- **Package Coexistence & Disambiguation Appeals**: Competing packages providing distinct trade-offs for the same capability (e.g. `fast_json` vs `simple_json`) are unconditionally welcomed. Permutation folding (`foo_bar` vs `bar_foo`) serves as an auditor guardrail against bot duplication, but never blocks needed packages: authors bypass false collisions via `allow_permutation_collision = true` and `disambiguation = "..."` in `rb.toml` or via scoped names.
- **Ops Engine Inheritance & 3-Round Review/Fix**: All ecosystem orchestrators (`rb-pkg-*/ops`, `rb-apps-org/ops`, `authorss81/rbos-ops`) inherit the proven core engine from `rbops` (`dispatch.sh`, `worker.sh`, `verify.sh`, 3 review rounds, 3 fix rounds), tailored for rapid single-target delta testing.
- **Perpetual Self-Dispatching Auditors**: When pending queues drain (`pending == 0`), an autonomous audit workflow scans gaps against industry benchmarks (PyPI, crates.io, POSIX, LSP 3.17) and automatically synthesizes the next batch of phases.
- **Dynamic Write Mandate**: Agents must flush tests, scaffoldings, or implementations to disk at least once every 15–30 minutes to eliminate timeout progress loss.
- **Delta Testing Protocol (Single-Target Gates)**:
  - In `rb-pkg-ops`, phase and PR gates test *only* the modified package (`packages/<pkg>/tests/`) in 1–3 seconds, eliminating wasteful $O(N)$ regression runs.
  - In `rb-apps-ops`, gates test *only* the modified application (`apps/<app>/tests/`).
  - In `rbops` (compiler core), full test suite execution (3,243+ tests) is mandatory because core compiler changes affect the entire grammar and VM.
  - In `rbos`, bottom-up regression tests validate the modified kernel layer and its upper dependencies.
- **Post-130 SemVer Differentiation & `v1.0.0` Gate (Phase 131+)**: Automated semantic versioning begins at `phase-131` atop the `v0.2.0` baseline. `rbops.yml` differentiates **PATCH** (`0.2.1` for bug fixes/warnings/docs), **MINOR** (`0.3.0` for new modules, keywords, VM upgrades, or pre-1.0 milestones), and **MAJOR** (`1.0.0` explicitly unlocked once **10,000+ native packages** and real-world flagship apps pass nightly sweeps cleanly with frozen core ABI), tagging every release snapshot for instant rollback.
- **Production Backends & Real-World Apps Engine**: Rather than simple code snippets, the apps track (`rb-apps-org`) focuses on full-scale, working open-source applications and production servers ported natively into pure Redblue (Redis-compatible in-memory caching server, Express/FastAPI-grade REST backends, reverse proxies, embedded KV stores, terminal Git clients like lazygit, and system monitors like htop) powered by 200+ pooled OpenCode API keys.
- **Multi-Organization Parallelism Scaling & MIT Porting Engine (Strict 18 AI Runner Cap / 180 AI Workers + 20 Reserved CI Slots)**: Standard GitHub accounts enforce a verified limit of 20 concurrent runner jobs across an account/organization. AI worker concurrency is strictly capped at **18 concurrent runners per organization** (scaling to 180 concurrent AI workers across the 10 domain organizations, elastic to 360 with secondary key pools). This strictly guarantees that **2 runner slots in every organization (20 slots total across the ecosystem) are permanently reserved for nightly regression sweeps, automated PR gates, and compiler test runs**, ensuring continuous test verification is never starved or stuck in queues. Autonomous workers accelerate package generation by porting battle-tested open-source MIT/Apache-2.0 libraries (e.g. NumPy algorithms in `rb-pkg-math`, Express routers in `rb-pkg-web`, Lodash collections in `rb-pkg-data`) with strict licensing attribution in `rb.toml`.
- **Hybrid Gradual Typing Roadmap**: To combine the readability of dynamic typing with the robustness of static type systems, a hybrid gradual typing model (optional type annotations) is slated for Milestone 2.0 (Phase 160+), ensuring core VM stability remains unblocked through Phase 130.
- **CodeRabbit AI Review Integration**: All ecosystem repositories integrate the CodeRabbit GitHub App (`.coderabbit.yaml`) to perform automated AI-assisted code reviews on pull requests, enforcing Redblue idioms, zero-shim policy, test adequacy, and gate criteria before merging.
- **Resumable 6-Hour Nightly Regression Sweeps & Adaptive Cadence**:
  - A sweep tests all packages and applications against the latest `redblue` compiler release.
  - To respect GitHub's 6-hour job ceiling, execution checkpoints to `state/sweep_status.json` at the 5h 30m mark.
  - If tests remain, the workflow self-dispatches a fresh runner via `repository_dispatch` to resume from the cursor, automatically isolating compiler degradation from individual package bugs.
  - **Adaptive Cadence & Scaling**: Scaled for an initial baseline of **100,000 packages** (with elastic expansion to 1–10M). Sweep cadence runs daily for $\le 10,000$ packages, and adaptively shifts to bi-daily (every 48h) or weekly per category once registry size exceeds 50,000+ packages to prevent CI exhaustion.
- **Cross-Repo Out-of-Scope Feedback Protocol (`[BLOCKED_BY_CORE]`)**:
  - If a package or application requires syntax, built-ins, or compiler features not yet in Redblue, workers must NEVER hack the compiler in the package repo.
  - Workers log the requirement in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` with status `[BLOCKED_BY_CORE]`, mark the package phase as deferred upstream, and immediately proceed to the next package.
  - `rbops` synthesizes and lands the compiler phase; once resolved on `main`, a dispatch unblocks and resumes the package.
- **Automated Fault Attribution & Deep Fleet Audit**:
  - When sweep tests fail, an automated evaluator bisects against prior compiler releases ($C_{prior}$ vs $C_{new}$) and classifies the failure.
  - If intentional compiler safety/hardening broke unsound package code, it attributes the failure as `[PACKAGE_OBSOLESCENCE]`, dispatches an autonomous `package-fix` (or `app-fix`, `kernel-fix`) worker, and triggers a deep fleet audit scanning the entire registry for identical antipatterns to queue proactive batch migrations.
  - If valid syntax or execution regressed unexpectedly, it attributes the failure as `[COMPILER_REGRESSION]` and logs an isolated reproduction to `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` for `rbops`.
- **Pre-130 Staging vs. Post-130 Dispatch Playbook**:
  - Organizations, repository shells, CI workflow files, and organization-level secrets (`OPENCODE_KEY_1..20`) are staged and verified in advance via dry-run smoke tests.
  - Production phase workers remain locked (`pending == 0`) until Phase 130 lands on `main` to ensure code is synthesized against a frozen, verified language core.

> [!IMPORTANT]
> **Temporary Personal Fallback (`authorss81/rb-packages` & `authorss81/rb-apps`) Recovery Rule:**
> While the 10 external GitHub organizations (`rb-pkg-*`, `rb-apps-org`) are suspended/flagged, `authorss81/rb-packages-ops` and `authorss81/rb-apps-ops` act as consolidated personal fallbacks under `authorss81` (sharing `authorss81`'s 20-runner concurrent cap alongside `rbops` and `rbos-ops`), and API keys are provisioned via `.\scripts\setup_org_secrets.ps1 -ActiveOnly` (`12` to `authorss81/rb-packages-ops`, `4` to `authorss81/rb-apps-ops`, `1` to `authorss81/rbos-ops`; `0` idle/shared keys on suspended orgs or paused `rb-lean`).
> - **Pause `authorss81/rb-packages-ops` once the 9 `rb-pkg-*` orgs are unlocked** and follow this **Zero-Loss Migration Checklist** before deleting any `authorss81` fallback repos:
>   1. Add `phases/.stop` to `authorss81/rb-packages-ops` and `authorss81/rb-apps-ops` and wait for active `worker.yml` runs to finish so commits and `refs/heads/wip/*` settle.
>   2. Copy every `packages/<pkg>/` by domain into `rb-pkg-<domain>/packages` (and `apps/<app>/` into `rb-apps-org/apps`).
>   3. Split `phases.json` by domain into each `rb-pkg-<domain>/ops/phases.json` (preserving `completed`, `slice`, `attempts`, `deferred_attempts`, `duplicate_of`, and `pending` hardening slices) and push every `refs/heads/wip/<phase_id>` ref to the matching destination `ops` repo so workers auto-resume mid-slice work cleanly.
>   4. Update `authorss81/rb-pkg/index/*.json` and `capabilities/*.json` pointers to `rb-pkg-<domain>/packages` (plus any unindexed packages).
>   5. Verify `sha256sum` parity on all migrated files, run `ops-core/verify.sh` / nightly sweeps across all restored repos, verify `git ls-remote --heads` for every `wip/*` ref, and re-run `.\scripts\setup_org_secrets.ps1` **without `-ActiveOnly`** before archiving/deleting fallback repos.
> - Reclaim those `authorss81` runner slots for `rbops` / `rb-apps-ops` (and `rbl-os/ops` in its own org), and let the restored domain orgs take over at full worker parallelism.
> - **Non-Destructive Org Migration Rule:** When migrating a track to a dedicated organization without deleting the original repository (e.g., `authorss81/rbos` + `authorss81/rbos-ops` -> `rbl-os/rbos` + `rbl-os/ops`), keep the original `authorss81/*` repos intact as a non-deleted archive, **immediately stop/lock the old `authorss81/*-ops` workflows (`phases/.stop` + `locked: true` + remove `.github/workflows/*.yml` and cancel any queued/in-progress runs)** so the old repo cannot diverge from the new org or burn shared `authorss81` runner/API quota, and ensure `scripts/sync_ecosystem_repos.py` preserves that stopped state on future syncs.
> - **Progress Reporting & Production-Readiness Audit Rule:** Whenever reporting progress, ALWAYS run `python scripts/ecosystem_progress.py` and **at the very top of your response**, report **both this window's delta (`+N`) and totals** for **`rbops`** (`+N` phases done, total done, active/stalled phase and why), **`rbl-os` / `rbos`** (completed/in-progress/pending phases + `+N` files/total files), **`rbl-ide`** (completed/in-progress/pending phases + `+N` files/total files), **`rbl-gui`** (completed/in-progress/pending phases + `+N` components/total components), **packages created (`+N` / total)**, **slices hardened (`+N`: `pkg +X, app +Y`)**, **apps (`+N` / total)**, **lean proofs (`+N` / total)**, **package creation speed (`new_packages_per_hour`)**, and **slice hardening speed (`slices_hardened_per_hour`)** in this check window; then **always give a detailed report** covering: (1) `before -> now` totals, elapsed time, and newly developed packages/apps/components/phases since the previous check + velocity; (2) per-workflow status, last 10 executed run durations (excluding immediately cancelled queued runs), and manual log inspection across all active repos (`redblue`, `rbops`, `rb-packages`, `rb-apps`, `rbl-os`, `rbl-ide`, `rbl-gui`, `rean`); (3) exact `failure_details`, `ecosystem_time_wasted`, **time wasted in this check window** (`wasted_time_this_window` / `waste_pct_this_window` in `delta_since_last_run`), and **`workflow_rotation_quota_check`** (`no_key_mode`, temporary `300s` / 5-min fresh-VM respawn A/B test on `>=3` consecutive quota hits was evaluated (`0.29/hr` pkg phases vs `0.38/hr` under `120s`) and reverted to **`120s` (2m)**, `workflow_terminate_ok`, `new_quota_loaded` across `rbops` and ecosystem ops repos — if no-key mode fails persistently, alert immediately with `> [!CAUTION]` so the user can choose an alternative key/provider); (4) exact per-slice counts (`slice_dist`) plus `< 3` and `< 10` slices, `similar_package_pairs`, and `unindexed_packages`; (5) `.rbl` / `.redblue` vs `.rb` extension counts and newly added `.rb` file checks across all active repos (`rb-packages`, `rb-apps`, `rbl-os`, `rbl-gui`, `rbl-ide`); (6) all developed package names when total packages `< 200` (once `>= 200`, report newly added packages, totals before/now, domain breakdown, and slice counts instead of pasting all names); and (7) random package & app inspections with an honest production-readiness assessment (reporting why if any are not).
> - **`.rbl`-Only New-File Mandate:** All newly created Redblue source, module, and test files across every repository and organization (`redblue`, `rbops`, `rb-packages`, `rb-apps`, `rbl-os/rbos`, `rbl-gui/gui`, `rbl-ide/ide`, `rb-pkg-*`, `rb-apps-org`) MUST use the `.rbl` extension. NEVER create new `.rb` files (existing legacy `.rb` files remain readable/supported by `rb`, but any newly added `.rb` file is a regression).
> - **Immediate Root-Cause Fix & Regression Alert Rule:** Whenever a failure or caution regression is found while checking progress (in `regression_checks.regressions_detected`, `failure_details`, CI, release, nightly sweeps, or worker/auditor runs), **always automatically find and fix its root cause right then** (unless it is an out-of-scope compiler-core bug that belongs in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` or requires a blocked external action). If **fixed by you** right then, report it with a **`> [!IMPORTANT]` pink/purple banner**; if **still unfixed or needing user approval**, alert at the top with a **`> [!CAUTION]` red banner** explaining the root cause and concrete fix. Once a regression's fix is verified passing on GitHub CI (not just locally), do not keep re-alerting on that resolved item unless a new regression or new failure occurs.
> - **Stall Detection & Root-Cause Fix Rule:** Whenever a progress check shows zero new packages, zero progress, or unexpectedly low progress in one or more active repositories over a reporting window, do NOT just report `0` — manually inspect recent runs, logs, `phases.json`, and worker states for those stalled repos right then to find if anything is broken or stuck, fix the root cause permanently so it cannot recur, **and run a live smoke test + inspect an actual post-fix worker/model log** to verify `opencode run` executes cleanly without CLI/infra errors before declaring it fixed; alert the user once with a `> [!CAUTION]` notice explaining the stall and fix. **For every new feature, priority rule, or pipeline/workflow change**, always run the relevant smoke suite (and test edge cases such as ordering, empty/missing inputs, and concurrency) on GitHub CI before declaring it done.
> - **Duplicate / Similar Package Consolidation Rule:** Whenever `similar_package_pairs` appears in `ecosystem_progress.py` (or similar package names are found), ALWAYS automatically inspect their `src/` and `tests/` to verify whether they perform the same work. Keep the stronger/more complete implementation (merging any unique functions or edge-case tests from the weaker one, plus hardening its security/edge cases and verifying with `rb test` using `rb upgrade` without local compiling), remove the redundant duplicate from `authorss81/rb-packages` and `authorss81/rb-pkg`, and update `phases.json`.
> - **Open PR, Issue & Blocked-Phase Triage Rule:** Whenever checking progress (or when `open_prs_and_issues` / `phases.json` reports any open PR, issue, or blocked/needs_human phase across ecosystem repos), carefully read the code/markers/logs first and **directly fix, merge, or close obsolete items**. Any open **`Nightly Corpus Regression: <suite>`** issue in `authorss81/rbops` (flagged as `IMMEDIATE PRIORITY` in `regressions_detected`) takes **highest immediate priority even before `OUT_OF_SCOPE_FINDINGS_LEDGER.md` items** and must be fixed and verified before advancing new feature phases. Then report only current findings: if **still unfixed or needing user approval (critical)**, alert with a **`> [!CAUTION]` red banner**; if **fixed by you after finding it**, report with a **`> [!IMPORTANT]` pink/purple banner**; if **already resolved before and no longer exists**, do not re-report it.
> - **Repo Hygiene & Weird-File Guard Rule:** Whenever `stray_or_weird_files` appears in `ecosystem_progress.py` (e.g. stray root temp/probe files or control-character/non-ASCII filenames), immediately remove them from the affected repo, identify which test/worker created them in the repo root, and ensure `worker.yml` hygiene guards prevent them from ever being committed again.
> - **Worker Work Recovery & Patch Preservation Rule:** Whenever a worker run crashes, times out, or fails to push after doing work, always check its `worker-*-artifacts` (and any unlanded `.patch` / `logs/`), recover and land any valid passing changes if present, cancel any doomed in-flight runs still executing pre-fix workflow code, and re-dispatch fresh runs on the fixed workflow. Keep `worker.yml` snapshotting any unlanded `target-repo` diff into `work-worker-*.patch` (`if: always()`) before artifact upload so worker code is recoverable even on mid-run failures.
> - **Blocked Phase Investigation & Auto-Fix Rule:** Whenever any phase in `authorss81/rbops` or any ecosystem ops repo is marked `blocked`, `needs_human`, `blocked_permanent`, `blocked_infra`, or has an open `RBOPS blocked:` issue (which `ecosystem_progress.py` now flags directly in `regressions_detected`), NEVER ignore or only mention it — immediately inspect the phase markers/logs (`REPORT.md`, `*.gateout`, `rbops-wip/*` / `rbops-recovery/*`) and local `rb test` results, **automatically fix/recover and land it** (or reset/re-queue after fixing the underlying quota/infra bug so quota hits always record `inc_defer`), mark `.done` / close the issue, and report with a `> [!IMPORTANT]` pink/purple banner; only alert with a `> [!CAUTION]` red banner if it cannot be fixed automatically or needs user approval.
> - **Zero-Tolerance Root-Cause Fix & Unimplemented-Feature Boundary Rule:** Whenever any CI failure (including Windows-only test failures, path-escaping, or cross-platform assertion mismatches), `release.yml` / version-mismatch regression, `rbops` stall, sweep failure, or workflow regression is found, **always fix everything that can be fixed automatically without asking the user first, and eliminate its underlying root cause permanently** so the same class of failure cannot recur. **Never write an item to `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` if you can fix it faster yourself directly** (e.g., workflow/CI/release/ops/test-portability fixes — fix and trigger them right away without wasting `rbops` time). The **only** exceptions that remain `[CAUTION]` (or require asking the user) are (1) external blockers awaiting third-party/user-only action (e.g., GitHub organization reinstatement/creation or PAT token scopes), and (2) genuinely **unimplemented features in Redblue/`.rbl`** (e.g., missing stdlib/runtime primitives), which must be logged in [`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`](docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md) with `[BLOCKED_BY_CORE]` and immediate remediation priority for `rbops` to implement automatically.
> - **Stall, Failure & Workflow Log Investigation Rule:** Whenever **any** workflow fails, cancels unexpectedly, stalls, or shows suspicious zero-delta progress (e.g., `0` new packages or `0` slice hardenings over 5+ hours, `0` `rbops`/`rbos`/`gui`/`ide` completions, or rising `deferred_attempts`), **always read the actual workflow logs (`gh run view <id> --log` / `--log-failed`) first** across **all ecosystem tracks** (`authorss81/rbops`, `rbl-gui/ops`, `rbl-ide/ops`, `rbl-os/ops`, `authorss81/rbos-ops`, `authorss81/rb-packages-ops`, `authorss81/rb-apps-ops`, and any active `rb-pkg-*` / `rb-apps-org` repos) to see what is genuinely going wrong at runtime — never guess from status/conclusion alone. In particular, always check workflow logs for `review -> quota -> review` Groundhog-Day loops (only port `.rbops_wip_review` state persistence to `authorss81/rbops` if its logs show that loop). Perform a **thorough, deep architectural analysis** (comparing `ops-core` against `authorss81/rbops`, checking `wip/*` branch persistence/resume, review/fix state, quota handling, and sweep gates) and **fix every architectural problem or degradation immediately**.
> - **Speedup & `>= 95%` Rust-Parity Notice Rule:** Every progress report (`scripts/progress_report.py`) must report the latest `Compiler vs Rust Benchmark` release ratios (`rb` / `AOT` vs `rustc -O`) and surface a **purple `> [!IMPORTANT]` banner** the moment any tracked benchmark reaches **`<= 1.05×`** (`>= 95%` of Rust speed). See [`docs/STANDARD_BENCHMARKS.md`](docs/STANDARD_BENCHMARKS.md) for the CLBG / AWFY / Kostya / TechEmpower suite roadmap.
> - **4-Hour A/B Quota Test Reminder (`2 × 3` vs `1 × 4`, Reset `2026-12-30T09:56Z` after `ops-2` `+x` fix):** Compare **`rbl-gui/ops` + `rbl-gui/ops-2`** (`2` ops repos × `3` workers = `6` total) against **`1 × 4` control** (`authorss81/rb-packages-ops` / `rbl-app/ops`) after ~4 hours (`invoking model -> quota` duration and completed phases). **Only roll out `6 ops repos × 3 workers` (existing `ops` + `5` more per org) if `2 × 3` outperforms `1 × 4`.** Planned layout when scaling: `pkg` = domain-sharded target repos + atomic CAS leases in `authorss81/rb-pkg`; `apps` = sector-sharded or single `rbl-app/apps` + index; `gui`/`ide` = single target repo (`components/` isolation + serialized PR merge queue); `os` = stays single kernel repo `rbl-os/rbos` (no extra `os` ops repos needed unless strictly scoped by subsystem).
> - **Same-Repo `GITHUB_TOKEN` & Permanent-Fix Rule:** Never rely on `GH_PAT` for same-repo workflow dispatch, retrigger, or state commits (`worker_dispatcher.yml`, `worker.yml` `retrigger`, `triage_evaluator.yml`) — always use `secrets.GITHUB_TOKEN` with `permissions: contents: write, actions: write` so an expired/rotated/invalid PAT can never stall the dispatcher pool with `HTTP 401: Bad credentials`. Keep `GH_PAT` strictly for cross-repo target pushes. Whenever any failure pattern repeats across runs or repos, fix the root cause permanently in `scripts/sync_ecosystem_repos.py` (or `rbops/dispatch.sh`) and roll it out to every active repo before closing the check.
> - **Cross-Repo Recovery & Artifact-vs-`wip/*` Audit Rule:** Whenever an auth failure, push rejection, or stall occurs on **any** ecosystem track (`rb-packages-ops`, `rbl-app/ops`, `rbl-gui/ops`, `rbl-ide/ops`, `rbl-os/ops`), download and inspect **every** recent `worker-*-artifacts` zip across **all** active repos (not just packages!), check every `*.patch` + `logs/wip_checkpoint.log` against `origin/wip/<phase>` commit timestamps, and recover any patch whose `origin/wip/<phase>` is missing or older than the artifact (never overwrite a newer live `wip/*` branch with an older patch).


### Complete Ecosystem Repository & Organization Roster (Full Paths)

All **15 GitHub owners** (`authorss81` + **14 organizations**) and **39 repositories** in the Redblue (`rbl`) ecosystem:

#### 1. Core Compiler, Registry & Personal Fallback Tracks (`authorss81`)
| Track / Role | Repository | Full GitHub URL | Local Checkout |
|---|---|---|---|
| **Core Language** | `authorss81/redblue` | https://github.com/authorss81/redblue | `C:\Users\USER\3D Objects\wsl\redblue` |
| **Core Ops** | `authorss81/rbops` | https://github.com/authorss81/rbops | `C:\Users\USER\3D Objects\wsl\rbops` |
| **Global Registry Index** | `authorss81/rb-pkg` | https://github.com/authorss81/rb-pkg | `C:\Users\USER\3D Objects\wsl\rb-pkg` |
| **Packages (Personal Fallback)** | `authorss81/rb-packages` | https://github.com/authorss81/rb-packages | — |
| **Packages Ops (Fallback)** | `authorss81/rb-packages-ops` | https://github.com/authorss81/rb-packages-ops | — |
| **Apps (Personal Fallback)** | `authorss81/rb-apps` | https://github.com/authorss81/rb-apps | — |
| **Apps Ops (Active)** | `rbl-app/ops` | https://github.com/rbl-app/ops | Targets `rbl-app/apps` (migrated from `authorss81/rb-apps-ops`, which is archived/stopped) |
| **Apps Ops (Archived)** | `authorss81/rb-apps-ops` | https://github.com/authorss81/rb-apps-ops | Stopped (`phases/.stop` + `locked: true` + workflows removed); preserved as archive |
| **OS (Original Archive)** | `authorss81/rbos` | https://github.com/authorss81/rbos | `C:\Users\USER\3D Objects\wsl\rbos` |
| **OS Ops (Original Archive)** | `authorss81/rbos-ops` | https://github.com/authorss81/rbos-ops | — |
| **IDE (Original/Legacy)** | `authorss81/rb-ide` | https://github.com/authorss81/rb-ide | — |
| **IDE Ops (Original/Legacy)** | `authorss81/rb-ide-ops` | https://github.com/authorss81/rb-ide-ops | — |

#### 2. Dedicated Subsystem & Formal Math Organizations (4 Orgs / 8 Repos)
| Organization | Code / Target Repo | Ops Repo | Status / Local Checkout |
|---|---|---|---|
| `rbl-os` | https://github.com/rbl-os/rbos | https://github.com/rbl-os/ops | Sovereign OS track |
| `rbl-gui` | https://github.com/rbl-gui/gui | https://github.com/rbl-gui/ops | GUI components track |
| `rbl-ide` | https://github.com/rbl-ide/ide | https://github.com/rbl-ide/ops | LSP / IDE tooling track |
| `rb-lean` | https://github.com/rb-lean/rean | https://github.com/rb-lean/rean-ops | Paused; local: `C:\Users\USER\3D Objects\wsl\rean`, `C:\Users\USER\3D Objects\wsl\rean-ops` |

#### 3. Domain Package & Apps Organizations (10 Orgs / 20 Repos)
| Organization | Code / Target Repo | Ops Repo | Local Checkout |
|---|---|---|---|
| `rb-pkg-sys` | https://github.com/rb-pkg-sys/packages | https://github.com/rb-pkg-sys/ops | — |
| `rb-pkg-web` | https://github.com/rb-pkg-web/packages | https://github.com/rb-pkg-web/ops | — |
| `rb-pkg-net` | https://github.com/rb-pkg-net/packages | https://github.com/rb-pkg-net/ops | — |
| `rb-pkg-data` | https://github.com/rb-pkg-data/packages | https://github.com/rb-pkg-data/ops | — |
| `rb-pkg-math` | https://github.com/rb-pkg-math/packages | https://github.com/rb-pkg-math/ops | `C:\Users\USER\3D Objects\wsl\rb-pkg-math-packages`, `C:\Users\USER\3D Objects\wsl\rb-pkg-math-ops` |
| `rb-pkg-ai` | https://github.com/rb-pkg-ai/packages | https://github.com/rb-pkg-ai/ops | — |
| `rb-pkg-crypto` | https://github.com/rb-pkg-crypto/packages | https://github.com/rb-pkg-crypto/ops | — |
| `rb-pkg-media` | https://github.com/rb-pkg-media/packages | https://github.com/rb-pkg-media/ops | — |
| `rb-pkg-cli` | https://github.com/rb-pkg-cli/packages | https://github.com/rb-pkg-cli/ops | — |
| `rb-apps-org` | https://github.com/rb-apps-org/apps | https://github.com/rb-apps-org/ops | — |


## Resources

- [Library policy](LIBRARIES.md) — **read this before adding a stdlib module**:
  what is written in Redblue, what is a binding to a Rust crate, and what is not
  built at all
- [Language Specification](SPEC.md)
- [Grammar](docs/GRAMMAR.md)
- [Philosophy](PHILOSOPHY.md)
- [Roadmap](ROADMAP.md)
