# phase-164 — REVIEW-RESPONSE (round 2)

Round 2 of review. Each finding, what the tree did before, and what it does
now. Line numbers are the reviewed tree's; the fixes were made in
`src/ffi.rs`, `tests/ffi_test.rs` and `SPEC.md`.

### MAJOR 1. The `1000`-parameter assertion could not fail for the reason it claimed

`edge_a_thousand_parameter_signature_is_refused_at_the_bound` asserted
`!message.contains("1000")`, but the refusal message quotes the whole
signature (`void(int, int, …)`) and never contains the digits `1000` — the
assertion passed whether the bound was checked inside the parse loop or only
after the whole list had been materialised.

**Fixed.** The tail past the bound is now spelled `bogus`: parameters
`0..=16` are `int`, and every later one is `bogus`. A refusal produced inside
the loop stops at the seventeenth and never sees `bogus`; a refusal produced
after the list was read would hit `bogus` at the eighteenth and name it in an
`unknown type` message. The test asserts `!message.contains("bogus")`, which
now genuinely separates the two implementations, and also that the message is
under 512 bytes.

### MAJOR 2. `Primitive::Long`, `Primitive::Bool` and the NUL `char*` refusal had no tests

No test wrote a `long` parameter, a `bool` parameter, or a text carrying a
NUL where a `char*` was wanted — the `2^53±1` row AGENTS.md §3.2 names
explicitly was unchecked.

**Fixed.** Three integration tests drive the real `rb` binary:

- `edge_a_long_argument_is_accepted_at_two_to_the_fifty_third_and_refused_above_it`
  — `9007199254740992` (2^53) passes the argument checks and reaches the
  native-stage refusal; `18014398509481984` (2^54), its negative and
  `9007199254740994` (2^53 + 2, the nearest representable step above the
  bound; 2^53 + 1 rounds to 2^53 in an f64) are refused naming `2^53`; `1.5`
  is refused as not whole and text by type.
- `edge_a_bool_argument_accepts_only_yes_or_no` — `yes` and `no` reach the
  native stage; `1`, `"yes"` and `nothing` are refused naming `yes/no`.
- `edge_text_carrying_a_nul_byte_is_refused_where_a_char_pointer_is_wanted` —
  `"a\u0000b"` (the escape, since a raw NUL is a lexer error) is refused
  naming NUL and `char*`, while plain text reaches the native stage.

### MINOR 3. The over-bound message quoted the untruncated declaration

A 1,000-parameter declaration produced an error text about 1,000 parameters
long — the `Vec` stopped at the seventeenth, but the message proportional to
the input did not.

**Fixed.** `quote` limits the signature (and the offending parameter spelling
in `parse_primitive`) to at most 64 bytes, landing on a character boundary and
appending `…` when shortened. `edge_a_refusal_quotes_at_most_a_short_prefix_of_a_long_signature`
asserts a 100,000-byte answer type and a 100,000-byte parameter each produce
a message under 512 bytes with the ellipsis and without the 200-byte run;
`edge_the_quote_of_a_non_ascii_signature_stays_valid_text` pins the boundary
with `é` repeats.

### MINOR 4. `SPEC.md` omitted the `long` 2^53 refusal and the `bool` rule

The refusal list named the `int` range, the `f32` range, NUL `char*` and the
library-handle-for-`void*` case, but not the 2^53 rule enforced for `long`
nor the `yes`/`no` rule for `bool`.

**Fixed.** Both are in the list at `SPEC.md:1852-1859`: "a number larger than
2^53 where a `long` is wanted" and "a value that is not `yes` or `no` where a
`bool` is wanted". The prose also states that the serial is a printed
per-process counter, not a secret, and that a record rebuilt from a live
handle validates. `tests/doc_blocks_*.txt` SPEC.md line anchors for blocks
after the insertion were shifted by +4 and then +1 for the rewrap.

### MINOR 5. Handle refusal wording contradicted the registry's actual guarantee

Messages said "a handle cannot be written by hand / cannot be edited", but
the token is a deterministic printed counter (`NEXT_TOKEN`, starting at 1),
exposed in the handle record — as the module doc itself admits. A record
rebuilt from a live handle's own id and token validates; only an id or token
this process never issued (or an edited kind/token mismatch) is refused.

**Fixed.** The wording in `validate_in` now says what is checked: an id that
is not a slot number this process issued, a handle with no token, a handle
this process never issued, an edited token that is not the serial issued for
the id, and an edited kind. The module doc states the serial's visibility.
`edge_a_handle_record_rebuilt_from_a_printed_one_still_validates` pins the
actual accepted behaviour: a record rebuilt from `library.id` and
`library.token` is accepted by `ffi.symbol`.

---

# phase-164 — REVIEW-RESPONSE (round 3)

### MAJOR 1. The registry-bound test dirtied the process-global `REGISTRY`

`edge_the_handle_registry_is_bounded_and_reuses_closed_slots` drove
`register` / `handle_of` against the global `static REGISTRY`, filling it to
`MAX_HANDLES = 1024` and leaving it that way; any later in-process `ffi.open`
or `ffi.symbol` would then fail depending on test scheduling.

**Fixed.** The test now builds a local `let mut registry: Vec<Entry>` and
drives `register_in`, `validate_in`, and `close_entry` against it, so the
process-global registry is never touched. The same properties are still
pinned: the bound refuses the 1025th live handle naming `ffi.open` and
`live handles`, a closed slot is reused for slot 0, and a stale close carrying
the previous serial does not tombstone the reuse.

### MINOR 2. `NaN` slipped through the `float` range check

`number.abs() > F32_MAX` is false for `NaN`, so `NaN` was accepted as a
`float` while `int` and `long` refused it through their whole-number check.

**Fixed.** `Primitive::Float` now refuses a non-finite number explicitly with
a message naming `float`, the finite rule and the `f32` range; `SPEC.md` lists
"a non-finite number ... where a `float` is wanted" (line count unchanged).
`edge_a_non_finite_number_is_refused_for_float_and_accepted_for_double` pins
`NaN`, `+infinity` and `-infinity` refused for `float` while `NaN` is accepted
for `double` (the deliberate asymmetry: a `double` is a 64-bit float and
carries the value unchanged).

### MINOR 3. `HandleKind::Pointer` is deliberate scaffolding

Recorded in `phases/phase-164/FINDINGS.md`: no shipped call hands out a
pointer handle yet; the variant, its `address` label and the `void*`
validation arm are kept for the native invocation stage, and the pointer tests
pin only the registry-refusal behaviour of hand-written records until then.
