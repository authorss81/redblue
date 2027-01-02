# Package, App & GUI Component Creation Guide

This document defines the exact repository layout, authoring standards, verification gates, review protocol, registry registration, and push workflow for building production-grade Redblue (`.rbl`) packages, applications, and GUI components.

---

## 1. Where Files Live & Where They Push

| Track | Source Repository | Ops / Queue Repository | Directory Pattern |
| :--- | :--- | :--- | :--- |
| **Packages** | `authorss81/rb-packages` | `authorss81/rb-packages-ops` | `packages/<name>/` |
| **Applications** | `authorss81/rb-apps` | `authorss81/rb-apps-ops` | `apps/<name>/` |
| **GUI Components** | `rbl-gui/gui` | `rbl-gui/ops` | `components/<name>/` |
| **Registry Index** | `authorss81/rb-pkg` | — | `index/<aa>/<bb>/<name>.json`, `capabilities/<concept_id>.json` |
| **Core Compiler** | `authorss81/redblue` | `authorss81/rbops` | `src/`, `tests/`, `docs/` |

Before choosing any new name, download and check **all** existing and planned inventories to guarantee zero exact or normalized/stem collisions:
1. Target repo directory listing (`packages/`, `apps/`, `components/`).
2. Ops repo `phases.json` (pending, in-progress, completed, and skipped entries).
3. Registry `authorss81/rb-pkg` `index/` and `leases/` (for packages).

---

## 2. Canonical Directory Layout

### Package (`packages/<name>/`)
```
packages/<name>/
├── README.md                  # API reference, usage examples, attribution
├── package.json               # name, version, description, author, license, main, concept_id
├── rb.toml                    # [package] + [package.metadata.upstream] attribution
├── src/
│   └── <name>.rbl             # module <name> ... export ... end (>= 1,000 LOC real logic)
├── modules/
│   └── <name>.rbl             # Real file copy (avoid git symlinks; Windows flattens them!)
└── tests/
    ├── modules/               # Real file copy or resolved via native import (SYS-008)
    ├── <name>_test.rbl        # >= 10 deep tests covering nominal, boundary & error paths
    └── <name>_harden_test.rbl # >= 5 extra hardening tests added during audit round 2
```

> **Important (No Symlinks & `.rbl` Only):**
> - Every newly created Redblue source, module, and test file **must** use the `.rbl` extension. Never create new `.rb` files (gates reject them with exit code `9`).
> - Do **not** create `mode 120000` git symlinks (`ln -s`). Windows checkouts (`core.symlinks = false`) flatten them into broken 11-byte text files. Pre-commit guards and `ops-core/verify.sh` (exit code `10`) enforce this automatically. Copy the `.rbl` module file into `modules/` / `tests/modules/` directly until native `src/modules/` resolution (`SYS-008`) lands.

### Application (`apps/<name>/`)
Same structure under `apps/<name>/` with `rb.toml`, `redblue.manifest`, `src/<name>.rbl`, `modules/`, and `tests/<name>_test.rbl`.

### GUI Component (`components/<name>/`)
Same structure under `components/<name>/` with `rb.toml` (`targets = ["tui", "rbos-fb", "wasm"]`), `redblue.manifest`, `src/<name>.rbl`, and `tests/<name>_test.rbl`.

---

## 3. Code Quality & Authoring Standards

1. **Real, battle-tested scope (`>= 1,000 LOC` per package):**
   - Port proven algorithms and specs from MIT/Apache-2.0/BSD/ISC ecosystems (crates.io, PyPI, Go, npm, C) with explicit upstream attribution in `rb.toml` `[package.metadata.upstream]`.
   - Zero placeholders: no `TODO`, `FIXME`, `unimplemented!`, `placeholder`, dead stubs, or padding comments.
2. **Fail-closed error handling:**
   - Validate all public arguments (type, range, length, encoding, nil/nothing, NaN/Inf, bounds).
   - Reject malformed inputs cleanly using `assert(no, "<pkg>: <reason>")` or documented error records.
3. **Performance & memory discipline:**
   - Avoid O(n²) repeated string concatenation or full-list cloning inside hot loops where bounded/linear algorithms exist.
   - Guard recursive parsers/evaluators with explicit max-depth limits to prevent stack overflow / DoS.
   - Cap input sizes / iteration counts against unbounded loops or ReDoS.
4. **Pure `.rbl` idioms:**
   - Variables: `set x to value`; constants: `constant LIMIT to 100`.
   - Functions: `to name(arg1, arg2) ... give back result end`; export every public API via `export`.
   - Remember: Redblue numbers are IEEE 754 `f64` (exact integers up to 2^53); implement bitwise ops via arithmetic helpers (`floor(x / 2^k) mod 2`).
   - Full language specification lives in `authorss81/redblue`: `SPEC.md`, `docs/GRAMMAR.md`, and `docs/BYTECODE.md`.

---

## 4. Deep Testing Requirements

- Every new package/app/GUI component must include **at least 10 deep tests** covering:
  - Nominal happy paths across every exported function.
  - Real-world spec/parity vectors (RFCs, standard libraries, reference outputs).
  - Edge & boundary cases (empty, zero, negative, single-element, max-size, Unicode/UTF-8, duplicate keys, trailing delimiters, whitespace/BOM).
  - Error & adversarial paths (`try ... catch error ...`) verifying invalid inputs fail loudly with informative messages.
- Run tests per file from the package/app/component root (loop per file; directory mode fails on Windows):
  ```powershell
  cd packages\<name>
  rb test tests\<name>_test.rbl
  ```
- During round 2 hardening, add **at least 5 additional deep tests** per package (targeting `>= 15` tests total).

---

## 5. Two-Round Adversarial Review Audit

Follow the contract in `ops-core/agents/reviewer.md`:

- **Round 1 Audit (Logic, Security, Architecture, Heap/Perf):**
  1. Fake completion / weak assertions / swallowed errors / unreachable branches.
  2. Security & exploits (path traversal, injection, ReDoS, non-constant-time compares, integer overflow, resource exhaustion, unbounded recursion).
  3. Malformed & boundary inputs (empty, nil, NaN/Inf, invalid UTF-8, truncated frames, duplicate keys, div-by-zero).
  4. State mutation, aliasing, heap/allocation churn, O(n²) loops.
  5. Manifest/README drift vs actual exported functions.
  6. Any new `.rb` file or symlink (`[BLOCKER]`).
  - Fix every `[BLOCKER]` and `[MAJOR]` finding, then re-run all tests.
- **Round 2 Audit (Deep Verification & Hardening):**
  - Re-read modified code and tests line by line, verify fixes hold, add `>= 5` new hardening tests exposing subtle edge cases, and confirm every test file passes cleanly before marking `VERDICT: CLEAN`.

---

## 6. Registry Registration & Preventing Re-Picks

After tests and both audit rounds pass:

1. **Register in `authorss81/rb-pkg`:**
   - Index entry: `index/<name[0:2]>/<name[2:4]>/<name>.json`:
     ```json
     {
       "name": "<name>",
       "display_name": "<Title>",
       "org": "authorss81",
       "version": "0.1.0",
       "blake3": "<sha256_or_blake3>",
       "published_at": "<ISO-8601 UTC>",
       "status": "published"
     }
     ```
   - Capability entry: `capabilities/<concept_id>.json` using dotted `<domain>.<category>.<name>`.
2. **Update ops `phases.json` (with pull/rebase + 409 retry):**
   - Append completed entries (`status: "completed"`) to `authorss81/rb-packages-ops/phases.json`, `authorss81/rb-apps-ops/phases.json`, and `rbl-gui/ops/phases.json`.
   - Keep `pending` and `completed` integer totals consistent with the `phases` array.
3. **Commit & push safely:**
   - Always `git pull --rebase origin main` right before pushing (workers push continuously).
   - Never force-push; never leave stray scratch files (`_tmp_*`, `_dbg_*`, `*.bak`).
   - Run `rb` gate checks (`ops-core/verify.sh <target>`) conceptually or locally before pushing.
