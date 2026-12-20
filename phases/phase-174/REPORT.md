# Phase 174 — Audit & Harden Systems, Network, VFS Path Canonicalization & Limits

## Reproduced finding
`src/vfs.rs` promises that the playground's in-memory filesystem and the native
`std::fs` one are the same filesystem seen through two transports — "the two
builds' filesystem agrees by construction". They did not. A path carrying a NUL
byte is refused by `std::fs` (the host call takes a NUL-terminated string, so a
byte inside one would truncate the name), while `vfs::memory` stored it as a key:

```
native std::fs::write("a\0b", b"x") -> Err(InvalidInput, "file name contained an unexpected NUL byte")
vfs::memory::write("a\0b", "x")     -> Ok(())
vfs::memory::exists("a\0b")         -> true
```

Smallest command that showed it (`tests/vfs_path_boundary_test.rs`, the first
test written for this phase):

```
$ cargo test --test vfs_path_boundary_test edge_a_nul_byte_in_a_path_is_refused_by_both_filesystems
panicked at tests/vfs_path_boundary_test.rs:35:10:
a NUL byte must not be stored in the playground filesystem: ()
```

Every `memory::*` entry point reaches the store through one function,
`memory::normalize`, so the guard belongs there and one check covers reads,
writes, listings, copies, renames, `exists` and `is_file`. The refusal uses
`std::fs`'s own kind and sentence (`InvalidInput`, `file name contained an
unexpected NUL byte`) so a program that reads the message reads the same text
in both builds.

The second half of the finding is the network body cap: the phase's accept
criteria require timeout *and* max-body caps. The timeouts were already in
place and pinned by `edge_network_get_to_a_black_holed_address_gives_up`; the
body was not bounded at all — `network_get`/`network_post` called
`Response::text()`, which reads a body to the end and only then hands it back,
so a host that streams a gigabyte makes the interpreter allocate a gigabyte
before the program sees a byte of it.

Adversarial probes that already behaved correctly and were pinned rather than
changed: `..` escapes in the flat map (`../secret`, `data/../../secret` →
`NotFound`; `note.txt/..` → `NotADirectory`; `missing/..` → `NotFound`; `/../x`
clamped to `/x`), paths with spaces and apostrophes, unicode paths, the empty
path, a backslash being a filename character on POSIX, and `path::normalize` /
`path::join` agreeing with the filesystem's folding of `.`, `..` and repeated
separators.

## What changed
| File | Lines | What |
|---|---|---|
| src/vfs.rs | +27 −0 | `memory::normalize` now refuses any path containing a NUL byte with `InvalidInput`/`file name contained an unexpected NUL byte` (new `nul_in_path` helper carrying `std::fs`'s wording), before folding or keying the path. One guard at the single choke point covers `read_to_string`, `write`, `read_bytes`, `read_bytes_bounded`, `write_bytes`, `create_exclusive`, `append`, `remove_file`, `copy`, `rename`, `read_dir`, `exists` and `is_file`. |
| src/runtime.rs | +57 −8 | Added published `NETWORK_MAX_BODY_BYTES` (8 MiB) and `read_body_bounded(reader, limit)`, which reads through `Read::take(limit + 1)` so at most one byte past the cap is ever held; new `bounded_body(response, call, span)` checks the cap after that bounded read and raises a catchable `Runtime` error naming the limit. `network_get` and `network_post` now go through it instead of `Response::text()`. |
| src/runtime.rs | +92 −0 | Four `#[test]` functions in `runtime::tests` pin `read_body_bounded`'s boundary (limit + 1, exactly-at-limit, empty body and zero limit) and the published cap. |
| tests/vfs_path_boundary_test.rs | +389 −0 | New suite: nine `edge_*` tests over NUL paths, `..` escapes, empty paths, spaced paths, unicode paths, backslash-as-filename-character, and `path` helper agreement with the filesystem. Serialised with a `Mutex` because the playground store is one process-wide map. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_nul_byte_in_a_path_is_refused_by_both_filesystems | asserts a failure; malformed_input: native `std::fs` and `memory` must refuse a NUL path with the same `InvalidInput` kind and the same sentence, and `exists` must answer `false` |
| edge_every_filesystem_operation_refuses_a_nul_path | asserts a failure; malformed_input: all twelve `memory::*` entry points (read/write/copy/rename/exists/is_file/list/append/create_exclusive) refuse `"present.txt\0trailing"` as `InvalidInput` naming `NUL`, and the existing fixture is untouched by the refused write |
| edge_a_parent_escape_out_of_the_root_names_nothing | asserts a failure; out_of_bounds, malformed_input: `../secret`, `../../secret`, `data/../../secret` are `NotFound` for read and write and `exists` is `false`; in-root `data/../data/x.txt` still folds; `data/../data` is `IsADirectory`; `/../x.txt` cannot climb above the root |
| edge_a_parent_escape_through_a_file_is_not_a_directory | asserts a failure; out_of_bounds: `note.txt/..` is `NotADirectory` and `missing/..` is `NotFound`, not a silent lexical fold |
| edge_a_path_with_a_space_round_trips_unchanged | boundary, unicode: `"my notes/today's plan.txt"` writes, exists, reads back, lists by exact name, does not alias the unspaced spelling, and removes |
| edge_the_empty_path_names_nothing_in_either_filesystem | asserts a failure; empty: the empty path is `NotFound` for six operations matching the native `std::fs` kind, and `exists`/`is_file` are `false` |
| edge_a_unicode_path_round_trips_as_one_key | unicode: CJK + Cyrillic directory and file round-trip and list by their own characters; a truncated multi-byte spelling does not alias the file |
| edge_a_backslash_is_a_filename_character_in_the_playground | malformed_input: on POSIX a backslash does not split a name into a directory, so `a\b.txt` lists as one file and creates no directory `a` |
| edge_path_helpers_and_the_filesystem_agree_on_one_spelling | boundary: `path::normalize` collapsing repeated separators and folding `..` produces the key the filesystem stores; `..` above a root clamps in both; `path::join` puts a relative part under the root and lets an absolute part replace it |
| runtime::tests::edge_a_body_larger_than_the_limit_is_cut_off_one_byte_past_it | boundary, resource_limit: a 100-byte body with a limit of 10 returns 11 bytes, not 100 |
| runtime::tests::edge_a_body_exactly_at_the_limit_is_not_cut_off | boundary: a body of exactly the limit is returned whole |
| runtime::tests::edge_an_empty_body_and_a_zero_limit_read_as_empty | empty, boundary: empty body reads as no bytes; limit 0 returns exactly the one `there was more` byte |
| runtime::tests::edge_the_network_body_cap_is_published_and_bounded | resource_limit: `const` assertions that the cap is positive, above 64 KiB and at most 64 MiB, and that the published cap is the one in force (a body 5 bytes past it returns exactly cap + 1) |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy -- -D warnings | pass |
| cargo test --lib | 871 passed, 0 failed, 0 ignored |
| cargo test --test vfs_path_boundary_test | 9 passed, 0 failed, 0 ignored |
| cargo test --test wasm_test | 64 passed, 0 failed, 0 ignored |
| cargo test --test manifest_test | 110 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_modules_test | 136 passed, 0 failed, 0 ignored |
| rbops/verify.sh | pass |

## Edge-case matrix
- empty — covered: `edge_the_empty_path_names_nothing_in_either_filesystem` and `edge_an_empty_body_and_a_zero_limit_read_as_empty`.
- singleton — covered: a single-file directory listing (`my notes` holds one file) and a body of exactly the limit.
- boundary — covered: body at limit / one past limit / limit 0; `..` at the root; one-byte and multi-byte filenames.
- out_of_bounds — covered: `../secret`, `../../secret`, `data/../../secret`, `/../x.txt`, `note.txt/..`, `missing/..`.
- type_mismatch — N/A: every argument here is a path or a byte stream; the `path` and `files` builtins already refuse a non-path argument and that is unchanged.
- numeric_boundary — covered: the cap's own bounds (positive, >64 KiB, ≤64 MiB) and `limit + 1` arithmetic at 0 and at the published cap.
- unicode — covered: CJK + Cyrillic path round-trip, listing and non-aliasing of a truncated multi-byte spelling.
- nesting_recursion — N/A: no recursive structure changed; `read_body_bounded` is a single non-recursive `Read::take`.
- duplicate_missing_keys — covered: the refused NUL write must not create a second key beside `present.txt`, and `missing/..` must not fold onto the current directory.
- malformed_input — covered: NUL bytes in a path for all twelve entry points, `..` through a file, and a backslash in a POSIX filename.
- resource_limit — covered: `read_body_bounded` never holds more than `limit + 1` bytes, and `bounded_body` refuses a body past `NETWORK_MAX_BODY_BYTES` with a catchable `Runtime` error.

## Invariants touched
- None of the language surface changed: no keyword, no statement, no value kind.
- `network.get` / `network.post` now refuse a response body larger than 8 MiB with a catchable `Runtime` error instead of reading it all into memory.
- `network.get` / `network.post` decode a response body as UTF-8 with replacement characters (what `Response::text()` already did when the server declared no charset). A server-declared non-UTF-8 charset was previously honoured and is no longer, because `Response::text()` cannot be read through a bounded reader. No test, example or module depends on a declared charset.
- The playground filesystem (`vfs::memory`) now refuses a path containing a NUL byte, as `std::fs` always did; its error kind and message match `std::fs`'s exactly.

## Known gaps / follow-ups
- The charset difference above is the one behaviour `Response::text()` gave that a bounded read cannot reproduce without reading the body twice. `text_with_charset` is not available on a `Read`; honouring the header would need a charset decoder dependency, which is out of scope for a hardening phase.
- `files.read` is still unbounded on the native side (streaming line iterators are Phase 177); the cap added here is on the network boundary, which is the one a remote host controls.
- `vfs::rooted` collapses `\` to `/` unconditionally, which mangles a POSIX filename that contains a backslash. It is only reachable through the module-import search, where a module name is a `PascalCase` identifier, so no program can reach it today; recorded here rather than changed.
