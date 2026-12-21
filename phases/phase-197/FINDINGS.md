# Phase 197 — Out-of-scope findings

## 1. F-197-01 — no native or WebAssembly code generator exists behind `rb build`

**Severity:** major (blocks the roadmap's cross-compilation goal, not this
phase's CLI contract)
**Location:** `src/build.rs` (`resolve_target_for`, `encode_host_artifact`)
**Owner:** Phase 197 follow-up (Cranelift / WASI backend)
**Ledger entry:** `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` §I, `F-197-01`

### What is missing

`docs/FUTURE_ROADMAP_AND_DEFERRED.md:871-875` specifies Phase 197 as *"Compile
standalone, statically linked binaries for Linux, macOS, Windows, and ARM from
any host platform with a single flag"*, implemented by *"embedding Cranelift
multi-architecture backends and a minimal musl/libc stub inside the `rb`
binary"*.

Neither exists in this tree:

- There is no Cranelift (or any other) lowering pass from Redblue bytecode to
  machine code. `grep -rn cranelift Cargo.toml src/` returns nothing.
- There is no ELF/Mach-O/PE writer and no musl/libc stub linked into `rb`.
- There is no WebAssembly or WASI emitter.

`rb build` therefore implements only the half it can honour: it validates and
canonicalises the requested target, and it emits an artifact that actually runs
on this host — `.rbc` bytecode, or the current `rb` image with the compiled
program appended in a `RBLDEXE1` trailer. Every target it cannot execute is
refused before the source is read, naming what is supported instead.

### Reproduction

```
$ cargo run --bin rb -- build --target wasm32 examples/hello.rb
Error: rb build cannot produce 'wasm32': this build has no WebAssembly
code-generation backend. Supported targets: bytecode (.rbc, run with `rb vm`)
and x86_64-unknown-linux-gnu (.rba, a native executable)
$ echo $?
1

$ cargo run --bin rb -- build --target=linux-arm64 examples/hello.rb
Error: rb build cannot produce 'aarch64-unknown-linux-gnu' on this
x86_64-unknown-linux-gnu host: this build has no code-generation backend for a
foreign target, and writing an artifact no machine can execute would be worse
than refusing. ...
$ echo $?
1
```

Both refusals are pinned by `tests/build_target_test.rs`
(`edge_rb_build_wasm32_aliases_are_refused_with_a_reason_and_no_artifact`,
`edge_rb_build_refuses_a_foreign_triple_instead_of_writing_an_inert_artifact`)
and by the `src/build.rs` unit tests for `resolve_target_for`.

### Why it is not fixed here

Implementing a machine-code backend is a compiler milestone of its own: bytecode
to Cranelift SSA IR (roadmap Phase 191), machine-code emission and trampolines
(Phase 192), plus a WASI syscall surface for `wasm32-wasi`. It is not a
`rb build` CLI change, and a phase may not spend its budget on a second,
unrelated subsystem (AGENTS.md §1 rule 7).

### What this phase deliberately did *not* do

It did not write a `.wasm` or foreign-triple file that no machine can execute.
A `Target: wasm32-wasi` line printed over a container that is not a runnable
module would claim work that was never done — the failure mode the phase gate
exists to catch.
