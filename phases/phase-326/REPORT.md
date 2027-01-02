# Phase 326 — Add Welford online statistics and linear algebra decompositions

## What changed
| File | Lines | What |
|---|---|---|
| src/statistics.rs | +449 −13 | Added `Welford` / `OnlineBivariate`, overflow-safe scaling, `Welford::merge` (Chan parallel update, documented public Rust API), `covariance`, `spearman`, `z_scores`, `linear_regression`; kept compensated summation as the primary `mean` path and wired `variance_of`/standard deviation to the stable accumulator (closes F-048-03). |
| src/matrix.rs | +1190 −40 | Added `dot`, `norm`, `rank`, `trace`, `det`, `inv`, `solve`, `lu`, `qr`, `cholesky`, `svd`, `eigvals` (symmetric Jacobi + scaled Hessenberg QR fallback), with finite-result and singular-input validation. `svd` runs one-sided Jacobi directly on `A` (never on `A^T A`) so ill-conditioned singular values and reconstruction stay accurate. Each elimination/factorization kernel reports a non-finite intermediate with its own operation name. Tiny non-zero pivots solve normally, non-finite intermediates/solves are refused, and `inv`/`solve` work budgets count right-hand-side columns. |
| src/stdlib.rs | +112 −0 | Registered 4 new math and 12 new matrix module builtins plus flat names, `MODULE_MEMBERS`, builtin names and signatures. |
| src/capability.rs | +16 −0 | Listed the new pure builtins in the capability table. |
| src/runtime.rs | +2 −1 | Allowed `.L` / `.U` properties on matrix values returned by `matrix.cholesky`. |
| tests/stats_linalg_test.rs | new file, 1026 lines | 17-test integration suite exercising both the interpreter and bytecode VM. |
| tests/stdlib_module_docs_test.rs | +87 −0 | Added answerable rows for the 16 new builtins. |
| SPEC.md, README.md, SURVEY.md | +78 / +20 / +72 | Documented the new statistics and linear algebra surface and updated survey counts. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | 1 row | Marked `F-048-03` `[RESOLVED]` with phase reference and pinning test. |
| tests/doc_blocks_{runs,fragments,known_fail}.txt | re-keyed | Re-keyed SPEC.md fenced blocks shifted by documentation additions. |

## Tests added
| Test | Edge class covered |
|---|---|
| `welford_mean_and_variance_handle_extreme_and_shifted_streams` | numeric boundary / huge and shifted finite values |
| `edge_mean_preserves_cancelling_low_order_term` | cancelling stream keeps the `1/3` residual on both engines |
| `edge_cholesky_fields_match_returned_factor_and_its_transpose` | Cholesky `.L`/`.U` fields match the factor and its transpose on both engines |
| `statistics_covariance_spearman_z_scores_and_regression_match_definitions` | happy paths and tie/average-rank definitions |
| `matrix_dot_norm_rank_trace_det_inv_and_solve` | matrix operations, tiny-pivot determinant and solver residual |
| `matrix_decompositions_reconstruct_operators` | LU, QR, Cholesky, SVD reconstruction invariants |
| `matrix_eigvals_returns_sorted_real_eigenvalues` | symmetric Jacobi and non-symmetric QR fallback |
| `edge_decompositions_handle_rectangular_zero_and_rank_deficient_matrices` | empty/zero, rectangular, rank-deficient, singular LU |
| `edge_statistics_and_matrix_operations_refuse_bad_input` | empty lists, type mismatch, singular/non-square/invalid-size inputs, complex eigenvalues, non-finite guards and both-engine refusal parity |
| `welford_merge_matches_a_single_pass_and_extreme_streams` | Chan merge of shifted and huge streams |
| `edge_welford_merge_handles_empty_and_opposite_extremes` | empty identity merge and opposite-sign overflow saturation |
| `edge_decompositions_and_statistics_refuse_malformed_inputs` | malformed rows, non-square LU, RHS shape, non-positive-definite Cholesky, complex eigenvalues, type mismatch (asserts failure) |
| `edge_eigvals_scales_extreme_finite_matrix_before_reducing` | near-`f64::MAX` non-symmetric matrix keeps finite correct eigenvalues |
| `edge_inv_and_solve_accept_tiny_nonzero_pivots_but_refuse_nonfinite_results` | tiny pivot accepted; overflowing inverse refused |
| `edge_jacobi_refuses_when_sweeps_are_exhausted` (unit) | Jacobi non-convergence refusal |
| `edge_qr_eigvals_refuse_when_iterations_are_exhausted` (unit) | shifted-QR non-convergence refusal |
| `edge_solve_work_budget_counts_the_right_hand_side_columns` (unit) | `inv`/`solve` work budget includes RHS columns |
| `edge_svd_ill_conditioned_matrix_reconstructs_accurately` | ill-conditioned `[[1, 1], [1, 1.00000001]]` reconstruction, tiny σ_min ≈ 5e-9, and orthonormality |
| `edge_statistics_extreme_scaling_paths_produce_finite_answers` | positive extreme-scale paths for `covariance`, `linear_regression`, and `z_scores([1e308, 0])` |
| `edge_decompositions_name_the_operation_on_nonfinite_intermediates` | operation-named non-finite diagnostics for `det`, `rank`, `lu`, `qr`, and `cholesky` |
| `edge_tiny_magnitudes_and_finite_determinants_keep_their_answers` | tiny-magnitude `z_scores` / `linear_regression`, finite mixed-extreme determinant, provenance-free Cholesky `.L` / `.U` equality |
| `edge_max_abs_propagates_nan_and_entry_points_refuse_it` (unit) | latent NaN input is rejected by `det`, `rank`, `cholesky`, `svd`, and `eigvals` |

Test matrix notes: `unicode`, `nesting_recursion`, `duplicate_missing_keys` are N/A for these numeric list/matrix kernels (no text or nested-record inputs). `resource_limit` is covered by the invalid-size / work-limit checks in `edge_statistics_and_matrix_operations_refuse_bad_input`. `malformed_input` is covered by malformed matrix shapes and non-list/non-number arguments. `empty`, `singleton`, `boundary`, `out_of_bounds`, `type_mismatch`, `numeric_boundary` are covered above.

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1243 passed, 0 failed |
| targeted integration suites | 242 passed, 0 failed (`stats_linalg_test` 17, `matrix_test` 23, `statistics_decimal_test` 34, `stdlib_module_docs_test` 90, `stdlib_module_names_test` 24, `stdlib_gap_survey_test` 9, `doc_blocks_test` 30, `stdlib_signature_docs_test` 15) |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-326"` | PREFLIGHT CLEAN — phase-326 |

## Invariants touched
- None. Language keywords, statement forms, file extensions, and `Value` variants unchanged.
- New failures are catchable `Runtime` errors, never panics or stored infinities/NaNs.
- Existing `mean`/`variance`/`standard_deviation` error behaviour preserved; `Welford` is exported from `src/statistics.rs`.

## Review round 4 fixes
- Statistics scaling now normalises tiny as well as huge magnitudes by a power of two, so `z_scores([0, 1e-200])` and `linear_regression([0, 1e-200], [0, 1])` no longer underflow to a false "never varies" refusal.
- Determinants accumulate pivots as a mantissa/exponent pair, so a finite result such as the diagonal `1e200 * 1e200 * 1e-200 = 1e200` is no longer refused because an intermediate product overflowed.
- `max_abs_of` propagates `NaN` and the scalar entry points treat a non-finite maximum as an error.
- Cholesky `.L` / `.U` are answered from matrix data through property access rather than stored as extra fields, so equal matrices compare identically regardless of provenance.

## Known gaps / follow-ups
- Non-symmetric `matrix.eigvals` returns real eigenvalues via Hessenberg shifted-QR and refuses complex-conjugate eigenvalues, non-convergence, and non-finite intermediates with a catchable `Runtime` error naming the operation.
- Iterative decompositions (`eigvals`, `svd`) and `inv`/`solve` budget work against the 500,000,000 multiply-add limit and refuse over-limit sizes with the limit named in the message.
- `matrix.cholesky` returns the lower factor and also exposes `.L` / `.U` convenience views.
- `Welford::merge` is a public Rust-library combinator for Rust embedders, documented in SPEC.md; no Redblue builtin constructs a streaming accumulator.
