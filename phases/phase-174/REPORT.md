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
| src/runtime.rs | +57 −8 | Added published `NETWORK_MAX_BODY_BYTES` (8 MiB) and `read_body_bounded(reader, limit)`, which reads through `Read::take(limit + 1)` so at most one byte past the cap is ever held; new `bounded_text(reader, charset, call, span)` checks the cap after that bounded read and raises a catchable `Runtime` error naming the limit, then decodes the body through the declared `Content-Type` charset (`encoding_rs`, defaulting to UTF-8) extracted by `response_charset`/`charset_from_content_type`. `network_get` and `network_post` now go through it instead of `Response::text()`. |
| src/upgrade.rs | +38 −3 | `fetch_release_timed` now reads the GitHub Releases response through `crate::runtime::read_body_bounded` with a 1 MiB `MAX_RELEASE_BODY_BYTES` metadata cap in `read_release_body`, returning a clean error naming the cap when the body is larger instead of unbounded `Response::text()`. Adds `edge_release_metadata_body_past_the_cap_is_refused`, which pins rejection one byte past the cap and acceptance exactly at it. |
| src/runtime.rs | +63 −10 | `charset_from_content_type` now splits the header through `content_type_parameters`, a quote-aware scanner, so a `;` inside a quoted parameter value (`foo="a;charset=utf-16"`) cannot be read as the start of a `charset` parameter; `bounded_text`, `decode_body`, `charset_from_content_type` and `content_type_parameters` are `#[cfg(not(target_arch = "wasm32"))]`, matching `response_charset`, so the documented wasm lib build no longer compiles three private unused functions. The unit tests that drive `bounded_text` carry the same gate; `read_body_bounded` stays unconditional. |
| Cargo.toml | +1 −0 | Declared `encoding_rs = "0.8"`, already in the dependency graph through `reqwest`, so the bounded body can be decoded with the server's declared charset. |
| src/runtime.rs | +124 −0 | Seven `#[test]` functions in `runtime::tests` pin `read_body_bounded`'s boundary (limit + 1, exactly-at-limit, empty body and zero limit), the published cap, `bounded_text`'s refusal of a body one byte past the cap (with span and message), a failing reader reported as a catchable `Runtime` error, acceptance of a body exactly at the cap, and charset-aware decoding with UTF-8 lossy fallback. |
| tests/vfs_path_boundary_test.rs | +389 −0 | New suite: nine `edge_*` tests over NUL paths, `..` escapes, empty paths, spaced paths, unicode paths, backslash-as-filename-character, and `path` helper agreement with the filesystem. Serialised with a `Mutex` because the playground store is one process-wide map. |
| tests/stdlib_module_names_test.rs | +145 −14 | Generalised the loopback server (`loopback_http_with`, raw bytes plus a chosen `Content-Type`; `loopback_http` stays as the `text/plain` wrapper) and added two end-to-end tests that serve a real response through `network.get`/`network.post`: one declares `charset=iso-8859-1` and pins that `0xE9` prints as `é` on both calls, the other serves a body one byte past 8 MiB and pins the catchable refusal instead of the body being printed. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_nul_byte_in_a_path_is_refused_by_both_filesystems | asserts a failure; malformed_input: native `std::fs` and `memory` must refuse a NUL path with the same `InvalidInput` kind and the same sentence, and `exists` must answer `false` |
| edge_every_filesystem_operation_refuses_a_nul_path | asserts a failure; malformed_input: the twelve loop entries `read_to_string`, `read_bytes`, `read_bytes_bounded`, `write_bytes`, `create_exclusive`, `append`, `remove_file`, `copy` (source and target), `rename` (source and target) and `read_dir` refuse `"present.txt\0trailing"` as `InvalidInput` naming `NUL`; `exists` and `is_file` are asserted `false` outside the loop (they answer rather than error), and the fixture is untouched by the refused write. `memory::write` is covered by `edge_a_nul_byte_in_a_path_is_refused_by_both_filesystems`. |
| edge_a_parent_escape_out_of_the_root_names_nothing | asserts a failure; out_of_bounds, malformed_input: `../secret`, `../../secret`, `data/../../secret` are `NotFound` for read and write and `exists` is `false`; in-root `data/../data/x.txt` still folds; `data/../data` is `IsADirectory`; `/../x.txt` cannot climb above the root |
| edge_a_parent_escape_through_a_file_is_not_a_directory | asserts a failure; out_of_bounds: `note.txt/..` is `NotADirectory` and `missing/..` is `NotFound`, not a silent lexical fold |
| edge_a_path_with_a_space_round_trips_unchanged | boundary, unicode: `"my notes/today's plan.txt"` writes, exists, reads back, lists by exact name, does not alias the unspaced spelling, and removes |
| edge_the_empty_path_names_nothing_in_either_filesystem | asserts a failure; empty: the empty path is `NotFound` for six operations matching the native `std::fs` kind, and `exists`/`is_file` are `false` |
| edge_a_unicode_path_round_trips_as_one_key | unicode: CJK + Cyrillic directory and file round-trip and list by their own characters; a truncated multi-byte spelling does not alias the file |
| edge_a_backslash_is_a_filename_character_in_the_playground | malformed_input: on POSIX a backslash does not split a name into a directory, so `a\b.txt` lists as one file and creates no directory `a` |
| edge_path_helpers_and_the_filesystem_agree_on_one_spelling | boundary: `path::normalize` collapsing repeated host separators (`MAIN_SEPARATOR`) and folding `..` produces the platform spelling; the playground store, which follows POSIX and splits only on `/`, folds the same segments for `dir/./file.txt`; `..` above a root clamps in both; `path::join` puts a relative part under the root and lets an absolute part replace it. The two halves use each side's own separator explicitly so the test is host-independent. |
| runtime::tests::edge_a_body_larger_than_the_limit_is_cut_off_one_byte_past_it | boundary, resource_limit: a 100-byte body with a limit of 10 returns 11 bytes, not 100 |
| runtime::tests::edge_a_body_exactly_at_the_limit_is_not_cut_off | boundary: a body of exactly the limit is returned whole |
| runtime::tests::edge_an_empty_body_and_a_zero_limit_read_as_empty | empty, boundary: empty body reads as no bytes; limit 0 returns exactly the one `there was more` byte |
| runtime::tests::edge_the_network_body_cap_is_published_and_bounded | resource_limit: `const` assertions that the cap is positive, above 64 KiB and at most 64 MiB, and that the published cap is the one in force (a body 5 bytes past it returns exactly cap + 1) |
| runtime::tests::edge_a_body_past_the_network_cap_is_refused_with_a_runtime_error | asserts a failure; resource_limit, boundary: `bounded_text` fed `NETWORK_MAX_BODY_BYTES + 1` bytes through a `Cursor` returns `Err(Error::Runtime)` preserving the source span and naming both `network.get` and the limit; a body of exactly the cap returns `Ok` whole and unaltered |
| runtime::tests::edge_a_reader_failure_is_reported_as_a_catchable_runtime_error | asserts a failure; resource_limit: a reader that fails mid-body yields `Err(Error::Runtime)` keeping the span and naming the failed read and cause, never a partial body |
| runtime::tests::edge_a_declared_charset_is_honoured_when_decoding_a_bounded_body | unicode, boundary: an `ISO-8859-1` body decodes `0xE9` to `é` (not U+FFFD); the same bytes with no charset or an unknown label fall back to UTF-8 with U+FFFD; `response_charset` reads quoted and unquoted `charset` parameters from a real `Content-Type` header; a `;` inside a quoted parameter value (`foo="a;charset=utf-16"`) does not start a parameter, so the real `charset=utf-8` is read and a charset spelled only inside quotes is `None` |
| tests/stdlib_module_names_test.rs::edge_network_decodes_the_charset_the_server_declared | asserts end-to-end glue: a loopback server sends `Content-Type: text/plain; charset=iso-8859-1` with the raw byte `0xE9`, and `network.get` and `network.post` both print `café`; pins the request method/path and the two exchanges, so dropping the charset, reading headers after the body, or bypassing `bounded_text` fails |
| tests/stdlib_module_names_test.rs::edge_network_refuses_a_body_past_the_cap_end_to_end | asserts a failure end-to-end; resource_limit: a loopback server sends `NETWORK_MAX_BODY_BYTES + 1` bytes and `network.get` must raise a catchable refusal (`try ... catch ... end`) rather than print the body, pinning that `network_get` actually calls `bounded_text` |
| upgrade::tests::edge_release_metadata_body_past_the_cap_is_refused | asserts a failure; resource_limit, boundary: a release metadata body one byte past `MAX_RELEASE_BODY_BYTES` is refused with an error naming the limit, while a body exactly at the cap is accepted whole |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (full suite) | 3951 passed, 0 failed, 0 ignored (dispatcher runs full gate after this review fix) |
| cargo test --lib | 875 passed, 0 failed, 0 ignored |
| cargo test --test vfs_path_boundary_test | 9 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_module_names_test | 24 passed, 0 failed, 0 ignored |
| cargo test --test upgrade_test | 23 passed, 0 failed, 0 ignored |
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
- unicode — covered: CJK + Cyrillic path round-trip, listing and non-aliasing of a truncated multi-byte spelling, and a declared `ISO-8859-1` charset decoding to `é` with U+FFFD only for undeclared/unknown charsets.
- nesting_recursion — N/A: no recursive structure changed; `read_body_bounded` is a single non-recursive `Read::take`.
- duplicate_missing_keys — covered: the refused NUL write must not create a second key beside `present.txt`, and `missing/..` must not fold onto the current directory.
- malformed_input — covered: NUL bytes in a path for all twelve entry points, `..` through a file, a backslash in a POSIX filename, and an unknown charset label falling back to UTF-8 lossy.
- resource_limit — covered: `read_body_bounded` never holds more than `limit + 1` bytes, and `bounded_text` refuses a body past `NETWORK_MAX_BODY_BYTES` with a catchable `Runtime` error naming the call and limit (pinned by `edge_a_body_past_the_network_cap_is_refused_with_a_runtime_error`, while a body exactly at the cap returns `Ok`), `edge_network_refuses_a_body_past_the_cap_end_to_end` pins the same refusal through `network.get` over a loopback socket, and `edge_release_metadata_body_past_the_cap_is_refused` pins the 1 MiB cap on the GitHub Releases metadata response.

## Invariants touched
- None of the language surface changed: no keyword, no statement, no value kind.
- `network.get` / `network.post` now refuse a response body larger than 8 MiB with a catchable `Runtime` error instead of reading it all into memory.
- `network.get` / `network.post` decode an already-bounded body through the `Content-Type` charset the server declared, defaulting to UTF-8 with replacement characters when there is none or the label is unknown — the same decoding `Response::text()` performed, now applied to the bounded bytes via `encoding_rs`.
- The playground filesystem (`vfs::memory`) now refuses a path containing a NUL byte, as `std::fs` always did; its error kind and message match `std::fs`'s exactly.
- The GitHub Releases metadata fetched by `rb upgrade` and the bare-REPL update notice is now capped at 1 MiB through `read_body_bounded`; an oversized response is a clean error rather than unbounded buffering.

## Known gaps / follow-ups
- `files.read` is still unbounded on the native side (streaming line iterators are Phase 177). The remote-controlled boundaries are now bounded: `network.get`/`network.post` bodies at 8 MiB and GitHub Releases metadata at 1 MiB. The update notice runs only on a bare interactive `rb` start (`args.len() == 1`, after the 24 h cache TTL), while `rb upgrade` fetches metadata explicitly with a 10 s timeout; `rb run file.rb`, `rb test` and other subcommands never call the update check.
- `vfs::rooted` collapses `\` to `/` unconditionally, which mangles a POSIX filename that contains a backslash. It is only reachable through the module-import search, where a module name is a `PascalCase` identifier, so no program can reach it today; recorded here rather than changed.
