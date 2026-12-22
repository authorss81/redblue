# Findings — phase-184

No open out-of-scope findings remain from review round 2.

The two items deferred in review round 1 were fixed in round 2:

- Contract failures now report the callable's declaration span instead of the
  last body statement (review finding 5).
- The formatter tracks parser-recorded clause head lines and keeps comments
  before, trailing and between contract clauses on their authored lines
  (review finding 4), so comments are no longer emitted below `guarantees`.

Review finding 3 described an expression walk in `src/testing/coverage.rs`; that
walker does not exist in this tree (coverage records statement lines only). See
`REPORT.md` review round 2 for the verification.
