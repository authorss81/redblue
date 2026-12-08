# Phase 202 — Findings

## [RESOLVED] The updater now fails closed when a release has no digest or checksum

`rb upgrade` used to install a non-empty download even when the release
published no digest, because `verify_download` treated the checksum as optional.
That is a supply-chain hole: the only validation left was "the body is not
empty".

The updater now requires an expected digest before it writes anything over the
running binary. GitHub computes a `sha256:<hex>` digest for every uploaded
release asset and returns it in the release JSON, so the current release
workflow's `rb` / `rb.exe` assets are already verifiable without a separate
`.sha256` asset. A `<asset>.sha256` asset is still accepted as a fallback.

```redblue
# src/upgrade.rs
let expected = match asset.digest.as_deref().filter(|digest| !digest.trim().is_empty()) {
    Some(digest) => digest.to_string(),
    None => {
        let checksum = release.asset(&checksum_name).ok_or_else(|| {
            format!(
                "release v{target} publishes neither a digest nor a '{checksum_name}' \
                 checksum; refusing to install an unverified binary"
            )
        })?;
        String::from_utf8_lossy(&download(&checksum.url)?).into_owned()
    }
};
let bytes = download(&asset.url)?;
verify_download(&bytes, Some(&expected))?;
```

`verify_download` itself also refuses `expected_sha256 = None`, so a future
caller cannot silently skip the digest. `tests/upgrade_test.rs` asserts the
fail-closed behaviour, and `src/upgrade.rs` has a unit test for a release with
no digest and no checksum asset.

## [RESOLVED] Release JSON is parsed with the language's JSON reader

The previous asset scanner treated the first `}` after an asset's `{` as the
object boundary, so the nested `uploader` object in a real GitHub response
truncated every asset before `browser_download_url` and the updater reported
that no `rb` asset existed. `Release::parse` now reuses
`crate::runtime::parse_json_document`, and
`tests/fixtures/github_release_v0.15.1.json` is a recorded real response whose
nested `uploader` objects and `sha256:` digests are asserted by
`edge_release_json_from_recorded_github_response_keeps_nested_assets`.

## [RESOLVED] Downloads are size-capped and the checksum is resolved first

`download` now refuses an asset whose declared or actual size exceeds the
256 MiB limit instead of buffering an unbounded body. `apply_release` also
resolves the digest/checksum before downloading the binary, so a release with
no way to verify it fails without transferring the binary.

## [RESOLVED] The download size cap is a tested pure helper

The cap moved into `read_capped(reader, declared, limit)`, which checks both a
declared `Content-Length` and the actual body length. The unit test
`edge_read_capped_rejects_declared_and_actual_oversize` exercises both
rejections and the exact-limit acceptance, so neither branch is untested.

## [RESOLVED] Only release-matrix platforms are mapped to an asset

`asset_name_for` now accepts only x86_64 Linux (`rb`) and x86_64 Windows
(`rb.exe`). macOS and every aarch64/arm64 combination are refused instead of
being mapped onto the x86_64 Linux binary, so `rb upgrade` can no longer replace
a working binary with an incompatible one.

## [RESOLVED] JSON nesting is bounded before recursion

`parse_json` now carries a depth counter and refuses nesting deeper than 128
levels. The limit is shared with the runtime's `json.parse`, and
`edge_release_json_rejects_deep_nesting` feeds `Release::parse` 10,000-level
arrays and objects to prove an untrusted response cannot overflow the stack.

## [RESOLVED] The staged binary is flushed before the swap

`install_binary` writes the staged file, sets its mode, calls `sync_all`, and
then renames it into place; on Unix it also fsyncs the parent directory. A
failed rename removes the staged file instead of leaking it beside the binary.

## [RESOLVED] A TTL refresh keeps the notice throttle

`cache_for_notice` now carries `notified` forward when the refreshed release is
the same one already announced, and only clears it for a genuinely different
release. `edge_cache_refresh_preserves_the_notice_throttle` pins the TTL
refresh path that the in-memory throttle test did not cover.

## [RESOLVED] JSON string escapes are tracked explicitly

`split_json_pairs` uses an escape flag that is consumed one character at a
time, so a string ending in a literal backslash (`\\` before the closing quote)
no longer leaves the splitter stuck "in string".
`edge_release_json_handles_a_string_ending_in_an_escaped_backslash` covers it.

## [RESOLVED] The notice runs only for the REPL

`run_cli` calls `maybe_notify` only for a bare interactive start
(`args.len() == 1`). `rb run file.rb`, `rb test`, and every other subcommand no
longer perform a network check or print a notice, even when stderr is a
terminal.
