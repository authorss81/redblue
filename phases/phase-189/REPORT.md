# Phase 189 — SIMD / Contiguous Array Numeric Kernels for `matrix`

## Finding reproduced

`src/matrix.rs` delegated elementwise addition, subtraction, multiplication,
division, scaling and matrix product to allocating `ndarray` operators with no
explicit contiguous or SIMD kernels:

```bash
grep -n '&left + &right\|left.dot\|&array \* factor' src/matrix.rs
```

Before the change the output was:

```text
464:                "matrix_add" => &left + &right,
485:            value_of(span, &(&array * factor))?
505:            value_of(span, &left.dot(&right))?
```

The first failing test was added in `src/matrix.rs` before the implementation:

```bash
cargo test --lib dense_kernels_match_scalar_baselines
```

and failed with the missing kernels:

```text
error[E0425]: cannot find function `dense_map_add` in this scope
error[E0425]: cannot find function `dense_scale` in this scope
error[E0425]: cannot find function `dense_dot` in this scope
```

## What changed

| File | Lines | What |
|---|---|---|
| `src/matrix.rs` | +532 −10 | Replaced allocating elementwise operators with in-place contiguous kernels that reuse the owned left `Array2<f64>` decoded from the matrix value. On x86_64 an AVX2 4-lane vector loop runs under runtime `is_x86_feature_detected!("avx2")`, with a portable scalar loop as the fallback; 4-wide chunk boundaries and remainders are preserved. Added length/shape/layout guards, clean `RuntimeError` refusals for non-contiguous or mismatched data, and a tiny-product `dense_dot` (≤ 64 multiply-adds) with checked dimension overflow while every larger `matrix.matmul` stays on `left.dot(&right)` (matrixmultiply dgemm). |
| `tests/matrix_test.rs` | +194 −1 | Pinned scalar-baseline agreement within `1e-12` for `matrix.add`, `matrix.subtract`, `matrix.multiply`, `matrix.divide`, `matrix.scale` and `matrix.matmul`, one-element matrices, empty/mismatched shape refusals, and non-numeric rejection by name. |
| `docs/PERFORMANCE_HISTORY.md` | +93 | Appended the mandatory same-machine before/after measurement entry, hardware profile, tested workloads and reproduction snippet for the contiguous in-place kernels. |

No language surface, `Value` variant, `Error` variant, stdlib member table or
existing test was changed. `matrix_add`, `matrix_subtract`, `matrix_multiply`,
`matrix_divide`, `matrix_scale` and `matrix_matmul` keep their public names,
validation order, error wording and plain `f64` accumulation order.

### Review findings addressed

1. **Measurement evidence / large `matmul` regression (MAJOR).** Back-to-back
   same-machine release timings were collected by timing the old `ndarray`
   operator against the new in-place kernel on the same pre-decoded buffers.
   The results are appended to `docs/PERFORMANCE_HISTORY.md`:
   - 1M-element add: `787.686 µs -> 542.680 µs` (`1.45x`)
   - 1M-element scale: `510.475 µs -> 272.000 µs` (`1.88x`)
   - 100k-element add: `49.923 µs -> 17.282 µs` (`2.89x`)
   - 100k-element scale: `20.163 µs -> 13.783 µs` (`1.46x`)
   - 1024-element add/scale: `234 ns -> 82 ns` (`2.85x`) / `153 ns -> 60 ns` (`2.55x`)
   - tiny dot: 1x1 `46 ns -> 15 ns` (`3.07x`), 2x2 `50 ns -> 20 ns` (`2.50x`),
     4x4 `58 ns -> 49 ns` (`1.18x`)
   - rejected scalar dot: 8x8 `79 ns -> 148 ns` (`0.53x`) and 400x400
     `2.864 ms -> 12.129 ms` (`0.236x`), so `matrix.matmul` keeps
     `left.dot(&right)` for every product above 64 multiply-adds, including the
     large 500x1000 by 1000x1000 case.
2. **False SIMD framing (MAJOR).** The previous scalar `as_chunks::<4>` loop and
   its "compiler vectorizes this" comments were removed. The elementwise path
   now uses real `std::arch::x86_64` AVX2 intrinsics (`_mm256_add_pd`,
   `_mm256_sub_pd`, `_mm256_mul_pd`, `_mm256_div_pd`, `_mm256_mul_pd` for
   scale) behind runtime feature detection, with an honest portable scalar
   fallback. No comment claims a property the code or measurement does not
   establish.
3. **Unreachable `ndarray` fallbacks (MINOR).** All decoded matrix values are
   standard-layout contiguous arrays (`Array2::from_shape_vec` in
   `decode_fields`). The builtins no longer fall back to `&left + &right` or
   `&array * factor`; a non-standard layout is refused with a catchable
   `RuntimeError`. `edge_contiguous_kernels_refuse_non_contiguous_layouts`
   constructs a genuinely non-contiguous `Array2` (`reversed_axes`) and drives
   the binary, scale and dot helpers to refusal, and also proves decoded
   matrices take the contiguous path and the builtin `matrix_add` /
   `matrix_scale` results match.
4. **Missing malformed-input coverage (MINOR).** Added truncated left, oversized
   left, truncated right, mismatched elementwise lengths and `checked_mul`
   overflow (`dense_dot(usize::MAX, ...)` and `dense_dot(2, usize::MAX, ...)`)
   assertions, plus the contiguous builtin-path and non-contiguous layout tests.
5. **Inconsistent elementwise ops / narrow scope (MINOR).** `matrix_subtract`,
   `matrix_multiply` and `matrix_divide` now share the same in-place contiguous
   path as `matrix_add` and `matrix_scale`; the integration test covers all five
   elementwise operations plus matmul. List-level kernels remain out of scope
   and are stated as such below (the phase is scoped to `matrix`).

## Tests added

| Test | Edge class covered |
|---|---|
| `dense_kernels_match_scalar_baselines` | happy path / chunk boundaries: add/subtract/multiply/divide/scale against scalar baselines, 2x3 times 3x2 dot, truncated right operand refused |
| `edge_dense_kernels_propagate_nan_and_handle_empty_or_single_elements` | numeric boundary / empty / singleton / malformed: NaN propagation, one-element dot/scale, empty slices, 2x0 times 0x3 zeros, chunk multiple-of-four and remainder, mismatched/truncated left and right operands, `checked_mul` overflow, eligibility thresholds |
| `edge_contiguous_kernels_refuse_non_contiguous_layouts` | malformed/layout and failure: genuinely non-contiguous `Array2` refused by binary, scale and dot helpers with catchable `RuntimeError`; decoded contiguous matrices take the kernel; shape mismatch refused; builtin `matrix_add`/`matrix_scale` outputs pinned |
| `edge_matrix_builtin_rejects_nan_elements_cleanly` | numeric boundary / failure: NaN matrix elements refused by `matrix_scale` and `matrix_add` with a catchable `RuntimeError` naming finite numbers |
| `edge_dense_matrix_kernels_match_scalar_baselines` | numeric boundary: fractional matrices' `matrix_add`, `matrix_subtract`, `matrix_multiply`, `matrix_divide`, `matrix_scale` and `matrix_matmul` match hand-written scalar baselines within `1e-12` relative tolerance |
| `edge_one_element_matrices_match_scalar_kernels` | singleton: 1x1 add, scale, matmul, sum and mean equal their scalar answers |
| `edge_dense_matrix_kernels_reject_empty_and_mismatched_inputs_cleanly` | empty / boundary / failure: mismatched add/matmul and 0x0-vs-0x1 shapes name both shapes; empty mean/min/max name the empty matrix |
| `edge_non_numeric_matrix_values_are_rejected_by_name` | type_mismatch / malformed_input / failure: text matrix values, text scale factors and non-matrix arguments are refused with the expected names |

### Edge-case matrix

| Row | Status |
|---|---|
| empty | covered — `edge_dense_kernels_propagate_nan_and_handle_empty_or_single_elements` pins empty add/scale slices and the defined 0x0 / 2x0 times 0x3 matrix behaviour; `edge_dense_matrix_kernels_reject_empty_and_mismatched_inputs_cleanly` pins empty `mean`/`min`/`max` failures with a catchable `RuntimeError`. Empty elementwise and product results stay defined as SPEC.md requires. |
| singleton | covered — `edge_one_element_matrices_match_scalar_kernels` and the one-element assertions in `edge_dense_kernels_propagate_nan_and_handle_empty_or_single_elements`. |
| boundary | covered — chunk multiples of four and remainder-of-one in the unit kernel test; non-square 2x3 times 3x2 product; eligibility boundary at 60 vs 66/64 multiply-adds. |
| out_of_bounds | covered — truncated/oversized left and right dense operands are refused before indexing; mismatched matrix dimensions are catchable `RuntimeError`s; existing matrix index bounds tests remain green. |
| type_mismatch | covered — `edge_non_numeric_matrix_values_are_rejected_by_name` covers text matrix elements, text scale factors, list-instead-of-matrix and number-instead-of-matrix arguments. |
| numeric_boundary | covered — NaN propagation through add/scale/dot, NaN matrix input refused with `RuntimeError`, fractional scalar-baseline agreement within tolerance, `usize` dimension overflow guarded, and existing f64 overflow/precision tests remain green. |
| unicode | N/A — the kernels operate only on `f64` slices and introduce no text path; non-numeric text is covered by the type-mismatch refusal. |
| nesting_recursion | covered — the dot kernel's nested row/column accumulation is exercised by the 2x3 times 3x2 and fractional matrix tests; no recursion is introduced. |
| duplicate_missing_keys | N/A — matrices are positional row-major arrays with no keyed access; no record key semantics changed. |
| malformed_input | covered — truncated/oversized left and right slices, mismatched lengths, dimension overflow, non-contiguous layout and non-numeric matrix elements all produce clean refusals; existing ragged/malformed matrix tests remain green. |
| resource_limit | covered — the kernels run only after the existing 1,000,000-element and 500,000,000 multiply-add limits; the existing work-limit threshold and over-limit tests remain green. |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 998 passed, 0 failed, 0 ignored |
| cargo test --test matrix_test | 23 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-189" | PREFLIGHT CLEAN (diff-based checks only) |

## Invariants touched

- None. The language surface, `Value` variants, `Error` variants, stdlib member
  table and existing matrix error messages are unchanged. The kernels preserve
  scalar accumulation order and NaN propagation exactly; non-finite results are
  still refused by `value_of`.

## Known gaps / follow-ups

- SIMD is x86_64 AVX2 with a portable scalar fallback; there are no aarch64
  NEON or wasm SIMD kernels yet.
- `matrix.matmul` keeps `ndarray`/matrixmultiply's dgemm for products above 64
  multiply-adds; a hand-written blocked/SIMD dgemm was not faster than
  matrixmultiply in the measured large case (0.236x).
- List-level auto-vectorization of `map`/`filter`/`sum` loops outside the
  `matrix` module remains future work and is not part of this phase.
