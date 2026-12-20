# Phase 164 — Findings

## Out-of-scope follow-up (not fixed in phase-164)

**`ffi.call` stops after validation.** `docs/FUTURE_ROADMAP_AND_DEFERRED.md:435-445`
(Phase 164) asks for `ffi.open`, `ffi.symbol` and `ffi.call` over real shared
libraries. This phase lands the capability gate, the opaque handle registry and
the strict signature/argument checker; `ffi.open` checks that the path names a
regular file but does not map it, and `ffi.call` refuses a valid declaration
naming the missing native invocation stage rather than fabricating a value.

Why it is deferred here rather than hacked in: the native stage needs a
platform-specific loader (`dlopen`/`dlsym` on Unix, `LoadLibrary`/`GetProcAddress`
on Windows), an `unsafe` call boundary with ABI-accurate argument marshalling,
and a real compiled `.so`/`.dylib` fixture in the test suite. A phase that
changed `Cargo.toml`, added a `build.rs` or a C fixture is a different phase.

Reproduction of the current, honest refusal:

```redblue
set library to ffi.open("libm.so.6")
set symbol to ffi.symbol(library, "cos")
set answer to ffi.call(symbol, "double(double)", [0.5])
say answer
```

Run with `rb run --allow-ffi file.rb`, it exits with a `RuntimeError` naming
`ffi.call` and "no native invocation stage". Without `--allow-ffi` it is a
`PermissionError` on the first call.

Next phase should keep the existing handle registry and signature grammar and
replace the refusal in `ffi::call` with a platform marshaller, adding a small
built-and-loaded fixture library to the test corpus. The handle record must not
expose a raw address to Redblue programs.
