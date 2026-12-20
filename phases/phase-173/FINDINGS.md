# Phase 173 — Out-of-scope findings

## Manifest subject mismatch (auditor action)
`rbops/phases.json` titles this phase "Audit & Harden Unicode Grapheme, Text
Slicing & Collection Semantics", but the source-level defect reproduced and
fixed in this phase is JSON object member splitting (`split_json_pair` /
`parse_json_object` in `src/runtime.rs`): a colon inside a quoted key was
treated as the key/value separator, so valid JSON such as `{"a:b": 1}` was
refused. The Unicode scalar text-slicing and list/collection parity work is
differential pinning of behaviour that already agreed on both engines;
extended grapheme cluster segmentation remains deferred to Phase 175.

Per AGENTS.md §1 the phase worker may not edit `rbops/phases.json`, so the
manifest title cannot be corrected here. The auditor should either retitle
this phase or split the JSON object-member parsing fix into its own concern
phase so the implementation lands under the subject it names.

## Suggested follow-up
- Extended grapheme cluster segmentation for text indexing/slicing (already
  tracked as Phase 175).
- Any additional JSON parser defects found by auditing the shared string
  scanner (`scan_json_string`) can now be fixed in one place.
