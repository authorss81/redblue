# Phase 348 Findings

## 1. Unconditional backslash normalization remains in module/cache path helpers (F-348-01)

**Status:** `[OPEN]` — logged in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` as **F-348-01**.

Phase 348 fixed `vfs::rooted` in `src/vfs.rs` so that on POSIX a backslash is
treated as an ordinary filename character and only the host separator is
normalized. The same defect class still exists in sibling helpers that call
unconditional `.replace('\\', "/")`:

- `src/manifest.rs:2277` — `cached_module_path`:
  `Some(absolute.to_string_lossy().replace('\\', "/"))`. This is on the live
  lockfile-module lookup path (`src/manifest.rs:3325`): a POSIX project root or
  cache directory whose name contains a literal `\` is rewritten into a
  different, non-existent path, so the locked module cannot be loaded.
- `src/package.rs:1052` — `write_cache_pointer`:
  `let text = cache.to_string_lossy().replace('\\', "/");` writes the mangled
  spelling into the cache pointer file.
- `src/doc_server.rs:1092` — renders a POSIX filename containing `\` with a
  slash separator in the doc-server listing.
- `src/build.rs:1408` — test expectation helper (unconditional normalization of
  the host output path).
- `src/repl/mod.rs:6917,8997,8998,9165,9263` — test helpers that quote a temp
  path into Redblue source with unconditional normalization.

### Reproduction (POSIX)

```rust
// POSIX: a directory name containing a literal backslash is a valid filename.
let root = std::env::temp_dir().join("rb-backslash-repro\\proj");
std::fs::create_dir_all(&root).unwrap();
// With a locked module cached under that root, `cached_module_path` returns
// ".../rb-backslash-repro/proj/..." (backslash rewritten to '/'), not the
// actual ".../rb-backslash-repro\\proj/..." path, so opening the returned
// module path fails with NotFound.
```

Shell form:

```sh
root=$'/tmp/rb-backslash-repro\\proj'
mkdir -p "$root"
# cached_module_path(root, digest, name) -> ".../rb-backslash-repro/proj/..."
# instead of ".../rb-backslash-repro\\proj/..."
```

The equivalent `vfs::rooted` repro before phase-348 was
`rooted(Path::new("subdir"), "a\\b.rb") == "subdir/a/b.rb"` instead of
`"subdir/a\\b.rb"`; the sibling helpers above still behave that way on POSIX.

### Suggested fix

Normalize only `std::path::MAIN_SEPARATOR` (as `vfs::rooted_with_separator`
does in `src/vfs.rs`) or use `Path`/`Component` handling, and add POSIX
backslash-preservation tests for `cached_module_path`, `write_cache_pointer`,
and the doc-server listing.
