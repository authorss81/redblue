# Phase 166 — Findings

Out-of-scope defects found while re-verifying the adopted work. Not fixed here
because they do not belong to gradual type annotations.

## F1 — `repl_color_test` fails whenever the ambient `TERM=dumb` (OPEN)

`tests/repl_color_test.rs:296`
`the_banner_is_ascii_when_asked_and_unicode_otherwise` removes `REDBLUE_ASCII`
and then asserts `!redblue::repl::banner::ascii_in_use()`. But
`ascii_in_use()` (`src/repl/banner.rs:84-91`) also returns `true` when
`TERM=dumb`, so in a shell that exports `TERM=dumb` the assertion is false by
design of the code under test.

Reproduction:

```
TERM=dumb cargo test --test repl_color_test
# the_banner_is_ascii_when_asked_and_unicode_otherwise ... FAILED
# "TERM=dumb or a set REDBLUE_ASCII should force ASCII"
env -u TERM cargo test --test repl_color_test
# 17 passed; 0 failed
```

The gate is unaffected in practice because it runs non-interactively with
`TERM` unset, but the test violates AGENTS.md §3.1 determinism ("no reliance on
environment"). The fix is to save and unset `TERM` for the default-rendering
half of that test, or to assert the documented `TERM=dumb` behaviour explicitly.
Left for the owning phase so this phase's diff stays on-topic.
