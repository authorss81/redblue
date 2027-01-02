//! Phase-326: numerically stable online statistics and linear algebra.
//!
//! Every answer is checked on both engines — the tree-walker and the bytecode
//! VM — because the statistics and matrix builtins live on the shared
//! `runtime::builtin` path and a regression in one engine must not hide behind
//! the other.

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{Error, Value, ValueKind};

#[track_caller]
fn both(source: &str) -> Value {
    let walked = redblue::run_source_value(source)
        .unwrap_or_else(|error| panic!("tree-walker failed on `{source}`: {error}"));
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("compiler failed on `{source}`: {error}"));
    let compiled = BytecodeVm::new()
        .run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode VM failed on `{source}`: {error}"));
    assert_eq!(
        walked, compiled,
        "the two engines disagree on the value of `{source}`"
    );
    walked
}

#[track_caller]
fn fails_both(source: &str) -> Error {
    let walked =
        redblue::run_source_value(source).expect_err(&format!("tree-walker accepted `{source}`"));
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("compiler refused `{source}`: {error}"));
    let compiled = BytecodeVm::new()
        .run(&chunk)
        .expect_err(&format!("bytecode VM accepted `{source}`"));
    assert_eq!(
        walked.message(),
        compiled.message(),
        "the two engines disagree on the failure of `{source}`"
    );
    walked
}

fn number(source: &str) -> f64 {
    match both(source).kind() {
        ValueKind::Number(number) => number,
        other => panic!("`{source}` should be a number, got {other:?}"),
    }
}

fn list_numbers(value: &Value) -> Vec<f64> {
    let ValueKind::List(items) = value.kind() else {
        panic!("expected a list, got {value:?}");
    };
    items
        .iter()
        .map(|item| match item.kind() {
            ValueKind::Number(number) => number,
            other => panic!("expected a number in the list, got {other:?}"),
        })
        .collect()
}

fn matrix_rows(value: &Value) -> Vec<Vec<f64>> {
    let ValueKind::List(rows) = value.kind() else {
        panic!("expected matrix rows as a list, got {value:?}");
    };
    rows.iter().map(list_numbers).collect()
}

fn assert_close(actual: f64, expected: f64, tolerance: f64, context: &str) {
    let difference = (actual - expected).abs();
    let scale = expected.abs().max(1.0);
    assert!(
        difference <= tolerance * scale,
        "{context}: got {actual}, expected {expected} (difference {difference})"
    );
}

fn assert_rows_close(actual: &[Vec<f64>], expected: &[&[f64]], tolerance: f64, context: &str) {
    assert_eq!(actual.len(), expected.len(), "{context}: row count differs");
    for (row_index, (actual_row, expected_row)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            actual_row.len(),
            expected_row.len(),
            "{context}: row {row_index} width differs"
        );
        for (col_index, (actual, expected)) in
            actual_row.iter().zip(expected_row.iter()).enumerate()
        {
            assert_close(
                *actual,
                *expected,
                tolerance,
                &format!("{context}[{row_index}, {col_index}]"),
            );
        }
    }
}

#[test]
fn welford_mean_and_variance_handle_extreme_and_shifted_streams() {
    let value = both(
        r#"
set huge to [1e308, 1e308, 1e308]
set shifted to [1000000001, 1000000002, 1000000003]
[
    mean(huge),
    variance(huge),
    standard_deviation(huge),
    math.mean(huge),
    math.variance(huge),
    mean(shifted),
    math.mean(shifted),
    variance(shifted),
    standard_deviation(shifted),
]
"#,
    );
    let numbers = list_numbers(&value);
    assert_eq!(numbers[0], 1e308);
    assert_eq!(numbers[1], 0.0);
    assert_eq!(numbers[2], 0.0);
    assert_eq!(numbers[3], 1e308);
    assert_eq!(numbers[4], 0.0);
    assert_eq!(numbers[5], 1000000002.0);
    assert_eq!(numbers[6], 1000000002.0);
    assert_close(
        numbers[7],
        0.6666666666666666,
        1e-12,
        "shifted population variance",
    );
    assert_close(
        numbers[8],
        0.816496580927726,
        1e-12,
        "shifted population standard deviation",
    );

    assert_eq!(
        number("mean([1e308, 1e308, -1e308, -1e308, 1e-308])"),
        2e-309,
        "cancellation must keep the tiny residual"
    );
    assert_eq!(
        number("variance([1e154, -1e154])"),
        1e308,
        "a finite variance whose squared-deviation sum overflows must stay finite"
    );
    assert_eq!(
        number("variance([1.7976931348623157e308, 1.7976931348623157e308])"),
        0.0
    );
}

#[test]
fn edge_mean_preserves_cancelling_low_order_term() {
    for source in [
        "mean([10000000000000000, 1, -10000000000000000])",
        "math.mean([10000000000000000, 1, -10000000000000000])",
    ] {
        assert_eq!(
            number(source),
            1.0 / 3.0,
            "`{source}` should keep the cancellation residual"
        );
    }
}

#[test]
fn edge_cholesky_fields_match_returned_factor_and_its_transpose() {
    let value = both(
        r#"
set a to matrix.from_lists([[4, 12, -16], [12, 37, -43], [-16, -43, 98]])
set factor to matrix.cholesky(a)
[
    matrix.to_lists(factor),
    matrix.to_lists(factor.L),
    matrix.to_lists(factor.U),
    matrix.to_lists(matrix.transpose(factor)),
]
"#,
    );
    let ValueKind::List(parts) = value.kind() else {
        panic!("cholesky fields should produce matrices: {value:?}");
    };
    let factor = matrix_rows(&parts[0]);
    let lower = matrix_rows(&parts[1]);
    let upper = matrix_rows(&parts[2]);
    let transposed = matrix_rows(&parts[3]);
    assert_eq!(
        lower, factor,
        "matrix.cholesky(a).L should equal the returned factor"
    );
    assert_eq!(
        upper, transposed,
        "matrix.cholesky(a).U should be the transpose of the returned factor"
    );
    assert_rows_close(
        &lower,
        &[&[2.0, 0.0, 0.0], &[6.0, 1.0, 0.0], &[-8.0, 5.0, 3.0]],
        1e-12,
        "cholesky .L values",
    );
}

#[test]
fn statistics_covariance_spearman_z_scores_and_regression_match_definitions() {
    assert_close(
        number("covariance([1, 2, 3], [2, 4, 6])"),
        4.0 / 3.0,
        1e-12,
        "population covariance",
    );
    assert_close(
        number("math.covariance([1, 2, 3], [2, 4, 6])"),
        4.0 / 3.0,
        1e-12,
        "math.covariance population covariance",
    );
    assert_close(
        number("covariance([1, 2, 3], [6, 4, 2])"),
        -4.0 / 3.0,
        1e-12,
        "negative population covariance",
    );
    assert_close(
        number("spearman([1, 2, 3, 4], [1, 3, 2, 4])"),
        0.8,
        1e-12,
        "Spearman with one inversion",
    );
    assert_eq!(
        number("spearman([1, 2, 2, 3], [10, 20, 20, 30])"),
        1.0,
        "equal ties rank equal and preserve a perfect monotone relation"
    );
    assert_eq!(number("math.spearman([1, 2, 3], [6, 4, 2])"), -1.0);
    let z = list_numbers(&both("z_scores([2, 4, 4, 4, 5, 5, 7, 9])"));
    assert_eq!(z, vec![-1.5, -0.5, -0.5, -0.5, 0.0, 0.0, 1.0, 2.0]);
    let math_z = list_numbers(&both("math.z_scores([2, 4, 4, 4, 5, 5, 7, 9])"));
    assert_eq!(math_z, z);

    let fields = list_numbers(&both(
        r#"
set fit to linear_regression([1, 2, 3, 4], [5, 7, 9, 11])
[fit.slope, fit.intercept, fit.r_squared, fit.correlation]
"#,
    ));
    assert_eq!(fields, vec![2.0, 3.0, 1.0, 1.0]);
    let math_fields = list_numbers(&both(
        r#"
set fit to math.linear_regression([1, 2, 3, 4], [5, 7, 9, 11])
[fit.slope, fit.intercept, fit.r_squared, fit.correlation]
"#,
    ));
    assert_eq!(math_fields, fields);

    let noisy = list_numbers(&both(
        r#"
set fit to linear_regression([1, 2, 3], [2, 4, 5])
[fit.slope, fit.intercept]
"#,
    ));
    assert_close(noisy[0], 1.5, 1e-12, "OLS slope");
    assert_close(noisy[1], 2.0 / 3.0, 1e-12, "OLS intercept");

    assert_close(
        number("covariance([1e154, -1e154], [1e154, -1e154])"),
        1e308,
        1e-12,
        "covariance scales extreme operands",
    );
    let extreme_z = list_numbers(&both("z_scores([1e308, -1e308])"));
    assert_eq!(extreme_z, vec![1.0, -1.0]);
    let extreme_fit = list_numbers(&both(
        "set fit to linear_regression([1e308, -1e308], [1e308, -1e308])\n\
         [fit.slope, fit.intercept, fit.r_squared]",
    ));
    assert_eq!(extreme_fit, vec![1.0, 0.0, 1.0]);
}

#[test]
fn edge_statistics_extreme_scaling_paths_produce_finite_answers() {
    assert_close(
        number("covariance([1e151, 5e150], [1e151, -5e150])"),
        1.875e301,
        1e-12,
        "covariance restores both scale factors",
    );
    assert_close(
        number("covariance([1e151, 5e150], [2, -2])"),
        5e150,
        1e-12,
        "covariance restores the x scale factor",
    );
    assert_close(
        number("covariance([2, -2], [1e151, 5e150])"),
        5e150,
        1e-12,
        "covariance restores the y scale factor",
    );
    let scaled_fit = list_numbers(&both(
        "set fit to linear_regression([1e160, 2e160, 3e160, 4e160], [2e160, 4e160, 6e160, 8e160])\n\
         [fit.slope, fit.intercept, fit.r_squared, fit.correlation]",
    ));
    assert_eq!(
        scaled_fit,
        vec![2.0, 0.0, 1.0, 1.0],
        "linear_regression restores both scales on a 1e160 stream"
    );
    let half_extreme = list_numbers(&both("z_scores([1e308, 0])"));
    assert_close(half_extreme[0], 1.0, 1e-12, "extreme z score positive");
    assert_close(half_extreme[1], -1.0, 1e-12, "extreme z score negative");
}

#[test]
fn edge_tiny_magnitudes_and_finite_determinants_keep_their_answers() {
    let z = list_numbers(&both("z_scores([0, 1e-200])"));
    assert_close(z[0], -1.0, 1e-12, "tiny z score lower");
    assert_close(z[1], 1.0, 1e-12, "tiny z score upper");

    let fit = list_numbers(&both(
        r#"
set fit to linear_regression([0, 1e-200], [0, 1])
[fit.slope, fit.intercept, fit.r_squared, fit.correlation]
"#,
    ));
    assert_close(fit[0], 1e200, 1e-12, "tiny x regression slope");
    assert_close(fit[1], 0.0, 1e-12, "tiny x regression intercept");
    assert_close(fit[2], 1.0, 1e-12, "tiny x regression r_squared");
    assert_close(fit[3], 1.0, 1e-12, "tiny x regression correlation");

    let determinant =
        number("matrix.det(matrix.from_lists([[1e200, 0, 0], [0, 1e200, 0], [0, 0, 1e-200]]))");
    assert_close(
        determinant,
        1e200,
        1e-12,
        "finite determinant must not overflow an intermediate pivot product",
    );

    let properties = both(
        r#"
set factor to matrix.cholesky(matrix.from_lists([[4, 12, -16], [12, 37, -43], [-16, -43, 98]]))
set plain to matrix.from_lists(matrix.to_lists(factor))
[
    factor is plain,
    factor.L is factor,
    factor.U is matrix.transpose(factor),
    matrix.add(factor, matrix.zeros(3, 3)) is plain,
]
"#,
    );
    let ValueKind::List(flags) = properties.kind() else {
        panic!("matrix properties should answer a list of booleans, got {properties:?}");
    };
    assert_eq!(flags.len(), 4, "all four matrix property checks run");
    for (index, flag) in flags.iter().enumerate() {
        assert!(
            matches!(flag.kind(), ValueKind::YesNo(true)),
            "matrix property check {index} should be yes, got {flag:?}"
        );
    }
}

#[test]
fn matrix_dot_norm_rank_trace_det_inv_and_solve() {
    let basics = both(
        r#"
[
    matrix.dot([1, 2, 3], [4, 5, 6]),
    matrix.dot(matrix.from_lists([[1, 2], [3, 4]]), matrix.from_lists([[5, 6], [7, 8]])),
    matrix.norm([3, 4]),
    matrix.norm(matrix.from_lists([[3, 0], [0, 4]])),
    matrix.rank(matrix.from_lists([[1, 2], [2, 4]])),
    matrix.rank(matrix.identity(3)),
    matrix.rank(matrix.zeros(2, 2)),
    matrix.trace(matrix.from_lists([[1, 2], [3, 4]])),
    matrix.det(matrix.from_lists([[1, 2], [3, 4]])),
    matrix.det(matrix.from_lists([[4, 7], [2, 6]])),
]
"#,
    );
    let basics = list_numbers(&basics);
    assert_eq!(
        basics,
        vec![32.0, 70.0, 5.0, 5.0, 1.0, 3.0, 0.0, 5.0, -2.0, 10.0]
    );
    let tiny_determinant = number("matrix.det(matrix.from_lists([[1, 0], [0, 1e-16]]))");
    assert_eq!(
        tiny_determinant, 1e-16,
        "a tiny but non-zero pivot must be multiplied into the determinant"
    );

    let inverse = matrix_rows(&both(
        "matrix.to_lists(matrix.inv(matrix.from_lists([[4, 7], [2, 6]])))",
    ));
    assert_rows_close(
        &inverse,
        &[&[0.6, -0.7], &[-0.2, 0.4]],
        1e-12,
        "inverse of [[4,7],[2,6]]",
    );

    let solved = both(
        r#"
set a to matrix.from_lists([[4, 1], [1, 3]])
set b to matrix.from_lists([[1], [2]])
set x to matrix.solve(a, b)
set residual to matrix.subtract(matrix.matmul(a, x), b)
[matrix.to_lists(x), matrix.to_lists(residual)]
"#,
    );
    let ValueKind::List(parts) = solved.kind() else {
        panic!("solve should return a pair of matrices: {solved:?}");
    };
    let solution = matrix_rows(&parts[0]);
    assert_rows_close(
        &solution,
        &[&[1.0 / 11.0], &[7.0 / 11.0]],
        1e-12,
        "solve matrix right-hand side",
    );
    let residual = matrix_rows(&parts[1]);
    assert_rows_close(&residual, &[&[0.0], &[0.0]], 1e-12, "solve residual");

    let list_solution = list_numbers(&both(
        "matrix.solve(matrix.from_lists([[4, 1], [1, 3]]), [1, 2])",
    ));
    assert_close(list_solution[0], 1.0 / 11.0, 1e-12, "solve list x0");
    assert_close(list_solution[1], 7.0 / 11.0, 1e-12, "solve list x1");

    let general = both(
        r#"
set a to matrix.from_lists([[2, 1, 0], [1, 3, 1], [0, 1, 4]])
set b to matrix.from_lists([[1], [2], [3]])
set x to matrix.solve(a, b)
set residual to matrix.subtract(matrix.matmul(a, x), b)
matrix.to_lists(residual)
"#,
    );
    assert_rows_close(
        &matrix_rows(&general),
        &[&[0.0], &[0.0], &[0.0]],
        1e-9,
        "3x3 solve residual",
    );
}

#[test]
fn matrix_decompositions_reconstruct_operators() {
    let qr = both(
        r#"
set a to matrix.from_lists([[4, 1, 2], [1, 3, 0], [2, 0, 5]])
set qr to matrix.qr(a)
[matrix.to_lists(matrix.matmul(qr.Q, qr.R)), matrix.to_lists(matrix.matmul(matrix.transpose(qr.Q), qr.Q))]
"#,
    );
    let ValueKind::List(qr_parts) = qr.kind() else {
        panic!("qr should return a pair of matrices: {qr:?}");
    };
    assert_rows_close(
        &matrix_rows(&qr_parts[0]),
        &[&[4.0, 1.0, 2.0], &[1.0, 3.0, 0.0], &[2.0, 0.0, 5.0]],
        1e-9,
        "QR reconstruction",
    );
    assert_rows_close(
        &matrix_rows(&qr_parts[1]),
        &[&[1.0, 0.0, 0.0], &[0.0, 1.0, 0.0], &[0.0, 0.0, 1.0]],
        1e-9,
        "QR orthogonality",
    );

    let lu = both(
        r#"
set a to matrix.from_lists([[0, 2, 1], [1, 3, 0], [2, 1, 5]])
set lu to matrix.lu(a)
set pa to matrix.matmul(lu.P, a)
set lower_upper to matrix.matmul(lu.L, lu.U)
set reconstructed to matrix.matmul(matrix.transpose(lu.P), lower_upper)
[matrix.to_lists(pa), matrix.to_lists(lower_upper), matrix.to_lists(reconstructed)]
"#,
    );
    let ValueKind::List(lu_parts) = lu.kind() else {
        panic!("lu should return a triple of matrices: {lu:?}");
    };
    let pa = matrix_rows(&lu_parts[0]);
    let l_u = matrix_rows(&lu_parts[1]);
    assert_rows_close(
        &pa,
        &l_u.iter().map(Vec::as_slice).collect::<Vec<_>>(),
        1e-9,
        "PA = LU",
    );
    assert_rows_close(
        &matrix_rows(&lu_parts[2]),
        &[&[0.0, 2.0, 1.0], &[1.0, 3.0, 0.0], &[2.0, 1.0, 5.0]],
        1e-9,
        "A = P^T L U",
    );

    let cholesky = both(
        r#"
set a to matrix.from_lists([[4, 12, -16], [12, 37, -43], [-16, -43, 98]])
set l to matrix.cholesky(a)
[matrix.to_lists(l), matrix.to_lists(matrix.matmul(l, matrix.transpose(l))), matrix.to_lists(l.L), matrix.to_lists(l.U)]
"#,
    );
    let ValueKind::List(chol_parts) = cholesky.kind() else {
        panic!("cholesky should return a matrix-shaped value: {cholesky:?}");
    };
    let expected_l = [
        &[2.0, 0.0, 0.0][..],
        &[6.0, 1.0, 0.0][..],
        &[-8.0, 5.0, 3.0][..],
    ];
    assert_rows_close(
        &matrix_rows(&chol_parts[0]),
        &expected_l,
        1e-9,
        "Cholesky L",
    );
    assert_rows_close(
        &matrix_rows(&chol_parts[1]),
        &[
            &[4.0, 12.0, -16.0],
            &[12.0, 37.0, -43.0],
            &[-16.0, -43.0, 98.0],
        ],
        1e-9,
        "Cholesky L L^T",
    );
    assert_rows_close(
        &matrix_rows(&chol_parts[2]),
        &expected_l,
        1e-9,
        "cholesky .L",
    );
    assert_rows_close(
        &matrix_rows(&chol_parts[3]),
        &[&[2.0, 6.0, -8.0], &[0.0, 1.0, 5.0], &[0.0, 0.0, 3.0]],
        1e-9,
        "cholesky .U",
    );

    let svd = both(
        r#"
set a to matrix.from_lists([[1, 2], [3, 4]])
set svd to matrix.svd(a)
[matrix.to_lists(matrix.matmul(svd.U, matrix.matmul(svd.S, svd.Vt))), matrix.to_lists(matrix.matmul(svd.U, matrix.matmul(svd.S, matrix.transpose(svd.V)))), matrix.to_lists(matrix.matmul(svd.U, matrix.transpose(svd.U))), matrix.to_lists(matrix.matmul(svd.V, matrix.transpose(svd.V))), matrix.to_lists(svd.S)]
"#,
    );
    let ValueKind::List(svd_parts) = svd.kind() else {
        panic!("svd should return a record: {svd:?}");
    };
    assert_rows_close(
        &matrix_rows(&svd_parts[0]),
        &[&[1.0, 2.0], &[3.0, 4.0]],
        1e-9,
        "SVD U S V^T reconstruction",
    );
    assert_rows_close(
        &matrix_rows(&svd_parts[1]),
        &[&[1.0, 2.0], &[3.0, 4.0]],
        1e-9,
        "SVD U S transpose(V) reconstruction",
    );
    assert_rows_close(
        &matrix_rows(&svd_parts[2]),
        &[&[1.0, 0.0], &[0.0, 1.0]],
        1e-9,
        "SVD U orthogonality",
    );
    assert_rows_close(
        &matrix_rows(&svd_parts[3]),
        &[&[1.0, 0.0], &[0.0, 1.0]],
        1e-9,
        "SVD V orthogonality",
    );
    let s = matrix_rows(&svd_parts[4]);
    assert_eq!(s.len(), 2);
    assert!(
        s[0][0] >= s[1][1],
        "singular values should be sorted descending"
    );
    assert_close(s[0][0], 5.464985704219043, 1e-9, "largest singular value");
    assert_close(s[1][1], 0.3659661906262576, 1e-9, "smallest singular value");
}

#[test]
fn edge_svd_ill_conditioned_matrix_reconstructs_accurately() {
    let value = both(
        r#"
set a to matrix.from_lists([[1, 1], [1, 1.00000001]])
set factors to matrix.svd(a)
set residual to matrix.subtract(matrix.matmul(factors.U, matrix.matmul(factors.S, factors.Vt)), a)
[
    matrix.to_lists(residual),
    matrix.to_lists(factors.S),
    matrix.to_lists(matrix.matmul(matrix.transpose(factors.U), factors.U)),
    matrix.to_lists(matrix.matmul(matrix.transpose(factors.V), factors.V)),
]
"#,
    );
    let ValueKind::List(parts) = value.kind() else {
        panic!("ill-conditioned SVD should return a record: {value:?}");
    };
    let residual = matrix_rows(&parts[0]);
    for row in &residual {
        for value in row {
            assert!(
                value.abs() < 1e-12,
                "ill-conditioned SVD residual was {value}"
            );
        }
    }
    let s = matrix_rows(&parts[1]);
    assert_close(
        s[0][0],
        2.000000005,
        1e-9,
        "ill-conditioned largest singular value",
    );
    let expected_small = 1e-8 / s[0][0];
    assert!(
        (s[1][1] - expected_small).abs() / expected_small < 1e-6,
        "ill-conditioned smallest singular value should be about 5e-9, got {}",
        s[1][1]
    );
    assert_rows_close(
        &matrix_rows(&parts[2]),
        &[&[1.0, 0.0], &[0.0, 1.0]],
        1e-9,
        "ill-conditioned SVD U orthogonality",
    );
    assert_rows_close(
        &matrix_rows(&parts[3]),
        &[&[1.0, 0.0], &[0.0, 1.0]],
        1e-9,
        "ill-conditioned SVD V orthogonality",
    );
}

#[test]
fn matrix_eigvals_returns_sorted_real_eigenvalues() {
    let values = list_numbers(&both(
        "matrix.eigvals(matrix.from_lists([[2, 1, 0], [1, 2, 1], [0, 1, 2]]))",
    ));
    assert_eq!(values.len(), 3);
    assert_close(
        values[0],
        2.0 - 2f64.sqrt(),
        1e-9,
        "smallest symmetric eigenvalue",
    );
    assert_close(values[1], 2.0, 1e-9, "middle symmetric eigenvalue");
    assert_close(
        values[2],
        2.0 + 2f64.sqrt(),
        1e-9,
        "largest symmetric eigenvalue",
    );

    let pair = list_numbers(&both("matrix.eigvals(matrix.from_lists([[2, 1], [1, 2]]))"));
    assert_eq!(pair.len(), 2);
    assert_close(pair[0], 1.0, 1e-12, "2x2 smallest eigenvalue");
    assert_close(pair[1], 3.0, 1e-12, "2x2 largest eigenvalue");

    let repeated = list_numbers(&both("matrix.eigvals(matrix.identity(3))"));
    assert_eq!(repeated, vec![1.0, 1.0, 1.0]);

    let triangular = list_numbers(&both("matrix.eigvals(matrix.from_lists([[2, 1], [0, 3]]))"));
    assert_close(triangular[0], 2.0, 1e-9, "QR fallback eigenvalue 1");
    assert_close(triangular[1], 3.0, 1e-9, "QR fallback eigenvalue 2");

    let companion = list_numbers(&both(
        "matrix.eigvals(matrix.from_lists([[0, 1, 0], [0, 0, 1], [6, -11, 6]]))",
    ));
    assert_eq!(companion.len(), 3);
    for (index, expected) in [1.0, 2.0, 3.0].iter().enumerate() {
        assert_close(companion[index], *expected, 1e-9, "companion eigenvalue");
    }
}

#[test]
fn edge_decompositions_handle_rectangular_zero_and_rank_deficient_matrices() {
    let svd_zero = both(
        r#"
set factors to matrix.svd(matrix.zeros(2, 3))
[
    matrix.to_lists(matrix.matmul(factors.U, matrix.matmul(factors.S, factors.Vt))),
    matrix.to_lists(matrix.matmul(matrix.transpose(factors.U), factors.U)),
    matrix.to_lists(matrix.matmul(matrix.transpose(factors.V), factors.V)),
    matrix.shape(factors.U),
    matrix.shape(factors.S),
    matrix.shape(factors.V),
    matrix.shape(factors.Vt),
]
"#,
    );
    let ValueKind::List(parts) = svd_zero.kind() else {
        panic!("zero SVD should return a record: {svd_zero:?}");
    };
    assert_rows_close(
        &matrix_rows(&parts[0]),
        &[&[0.0, 0.0, 0.0], &[0.0, 0.0, 0.0]],
        0.0,
        "zero rectangular SVD reconstruction",
    );
    assert_rows_close(
        &matrix_rows(&parts[1]),
        &[&[1.0, 0.0], &[0.0, 1.0]],
        0.0,
        "zero rectangular SVD U orthogonality",
    );
    assert_rows_close(
        &matrix_rows(&parts[2]),
        &[&[1.0, 0.0], &[0.0, 1.0]],
        0.0,
        "zero rectangular SVD V orthogonality",
    );
    assert_eq!(list_numbers(&parts[3]), vec![2.0, 2.0]);
    assert_eq!(list_numbers(&parts[4]), vec![2.0, 2.0]);
    assert_eq!(list_numbers(&parts[5]), vec![3.0, 2.0]);
    assert_eq!(list_numbers(&parts[6]), vec![2.0, 3.0]);

    for (matrix_source, expected_rows, expected_cols, k) in [
        ("[[1, 2], [3, 4], [5, 6]]", 3, 2, 2),
        ("[[1, 2, 3], [4, 5, 6]]", 2, 3, 2),
        ("[[1, 2], [2, 4]]", 2, 2, 2),
    ] {
        let source = format!(
            r#"
set a to matrix.from_lists({matrix_source})
set factors to matrix.svd(a)
set residual to matrix.subtract(matrix.matmul(factors.U, matrix.matmul(factors.S, factors.Vt)), a)
[
    matrix.to_lists(residual),
    matrix.to_lists(matrix.matmul(matrix.transpose(factors.U), factors.U)),
    matrix.to_lists(matrix.matmul(matrix.transpose(factors.V), factors.V)),
    matrix.shape(factors.U),
    matrix.shape(factors.S),
    matrix.shape(factors.V),
    matrix.shape(factors.Vt),
]
"#
        );
        let answer = both(&source);
        let ValueKind::List(parts) = answer.kind() else {
            panic!("SVD should return a record: {answer:?}");
        };
        let residual = matrix_rows(&parts[0]);
        assert_eq!(residual.len(), expected_rows);
        assert_eq!(residual[0].len(), expected_cols);
        for row in &residual {
            for value in row {
                assert!(
                    value.abs() < 1e-9,
                    "SVD residual for {matrix_source} was {value}"
                );
            }
        }
        let identity = |size: usize| -> Vec<Vec<f64>> {
            (0..size)
                .map(|row| {
                    (0..size)
                        .map(|col| if row == col { 1.0 } else { 0.0 })
                        .collect()
                })
                .collect()
        };
        let expected_identity = identity(k);
        let expected_refs: Vec<&[f64]> = expected_identity.iter().map(Vec::as_slice).collect();
        assert_rows_close(
            &matrix_rows(&parts[1]),
            &expected_refs,
            1e-9,
            &format!("SVD U orthogonality for {matrix_source}"),
        );
        assert_rows_close(
            &matrix_rows(&parts[2]),
            &expected_refs,
            1e-9,
            &format!("SVD V orthogonality for {matrix_source}"),
        );
        assert_eq!(
            list_numbers(&parts[3]),
            vec![expected_rows as f64, k as f64]
        );
        assert_eq!(list_numbers(&parts[4]), vec![k as f64, k as f64]);
        assert_eq!(
            list_numbers(&parts[5]),
            vec![expected_cols as f64, k as f64]
        );
        assert_eq!(
            list_numbers(&parts[6]),
            vec![k as f64, expected_cols as f64]
        );
    }

    let rank_deficient_s = matrix_rows(&both(
        "set factors to matrix.svd(matrix.from_lists([[1, 2], [2, 4]]))\n\
         matrix.to_lists(factors.S)",
    ));
    assert_eq!(rank_deficient_s.len(), 2);
    assert_eq!(rank_deficient_s[0][0], 5.0);
    assert!(rank_deficient_s[1][1].abs() < 1e-9);

    let rectangular_qr = both(
        r#"
set a to matrix.from_lists([[1, 2], [3, 4], [5, 6]])
set factors to matrix.qr(a)
[
    matrix.to_lists(matrix.matmul(factors.Q, factors.R)),
    matrix.to_lists(matrix.matmul(matrix.transpose(factors.Q), factors.Q)),
]
"#,
    );
    let ValueKind::List(parts) = rectangular_qr.kind() else {
        panic!("QR should return a record: {rectangular_qr:?}");
    };
    assert_rows_close(
        &matrix_rows(&parts[0]),
        &[&[1.0, 2.0], &[3.0, 4.0], &[5.0, 6.0]],
        1e-9,
        "rectangular QR reconstruction",
    );
    assert_rows_close(
        &matrix_rows(&parts[1]),
        &[&[1.0, 0.0, 0.0], &[0.0, 1.0, 0.0], &[0.0, 0.0, 1.0]],
        1e-9,
        "rectangular QR orthogonality",
    );

    let singular_lu = both(
        r#"
set a to matrix.from_lists([[1, 2], [2, 4]])
set factors to matrix.lu(a)
set product to matrix.matmul(factors.L, factors.U)
set residual to matrix.subtract(matrix.matmul(factors.P, a), product)
matrix.to_lists(residual)
"#,
    );
    assert_rows_close(
        &matrix_rows(&singular_lu),
        &[&[0.0, 0.0], &[0.0, 0.0]],
        1e-12,
        "singular LU factorization",
    );
}

#[test]
fn welford_merge_matches_a_single_pass_and_extreme_streams() {
    let mut merged = redblue::statistics::Welford::from_slice(&[1e9 + 1.0, 1e9 + 2.0]);
    merged.merge(&redblue::statistics::Welford::from_slice(&[
        1e9 + 3.0,
        1e9 + 4.0,
    ]));
    assert_eq!(merged.count(), 4);
    assert_close(merged.mean(), 1_000_000_002.5, 1e-9, "merged shifted mean");
    assert_close(merged.variance(), 1.25, 1e-9, "merged shifted variance");
    let mut huge = redblue::statistics::Welford::from_slice(&[1e308, 1e308]);
    huge.merge(&redblue::statistics::Welford::from_slice(&[1e308]));
    assert_eq!(huge.mean(), 1e308);
    assert_eq!(huge.variance(), 0.0);
}

#[test]
fn edge_welford_merge_handles_empty_and_opposite_extremes() {
    let mut accumulator = redblue::statistics::Welford::new();
    accumulator.merge(&redblue::statistics::Welford::new());
    assert_eq!(accumulator.count(), 0);
    assert!(accumulator.variance().is_nan());
    accumulator.merge(&redblue::statistics::Welford::from_slice(&[2.0, 4.0, 6.0]));
    assert_eq!(accumulator.count(), 3);
    assert_eq!(accumulator.mean(), 4.0);
    assert_close(accumulator.variance(), 8.0 / 3.0, 1e-12, "merge identity");
    let mut opposite = redblue::statistics::Welford::from_slice(&[1e308]);
    opposite.merge(&redblue::statistics::Welford::from_slice(&[-1e308]));
    assert_eq!(opposite.mean(), 0.0);
    assert!(opposite.m2().is_infinite() && opposite.m2() > 0.0);
    assert!(opposite.variance().is_infinite());
}

#[test]
fn edge_eigvals_scales_extreme_finite_matrix_before_reducing() {
    let values = list_numbers(&both(
        "matrix.eigvals(matrix.from_lists([[0, 0, 1], [1.5e308, 0, 0], [1.5e308, 0, 1]]))",
    ));
    assert_eq!(values.len(), 3);
    let expected = 1.5e308f64.sqrt();
    assert_close(values[0], -expected, 1e-9, "extreme smallest eigenvalue");
    assert!(
        values[1].abs() < expected * 1e-9,
        "the zero eigenvalue must stay small relative to the spectrum, got {}",
        values[1]
    );
    assert_close(values[2], expected, 1e-9, "extreme largest eigenvalue");
}

#[test]
fn edge_inv_and_solve_accept_tiny_nonzero_pivots_but_refuse_nonfinite_results() {
    let inverse = matrix_rows(&both(
        "matrix.to_lists(matrix.inv(matrix.from_lists([[1e-20, 0], [0, 1]])))",
    ));
    assert_rows_close(
        &inverse,
        &[&[1e20, 0.0], &[0.0, 1.0]],
        1e-12,
        "inverse with a tiny non-zero pivot",
    );
    let solved = list_numbers(&both(
        "matrix.solve(matrix.from_lists([[1e-20, 0], [0, 1]]), [1e-20, 2])",
    ));
    assert_close(solved[0], 1.0, 1e-12, "tiny pivot solve x0");
    assert_close(solved[1], 2.0, 1e-12, "tiny pivot solve x1");
    let overflow = fails_both("matrix.inv(matrix.from_lists([[1e-320, 0], [0, 1]]))");
    assert!(
        overflow.message().to_lowercase().contains("finite"),
        "an inverse that overflows the finite range must be refused, got: {}",
        overflow.message()
    );
}

#[test]
fn edge_decompositions_and_statistics_refuse_malformed_inputs() {
    assert!(
        redblue::run_source_value("matrix.det(matrix.from_lists([[1, 2]]))").is_err(),
        "determinant of a non-square matrix must be refused"
    );
    for (source, needle) in [
        ("matrix.lu(matrix.from_lists([[1, 2, 3]]))", "square"),
        ("matrix.qr(matrix.from_lists([[1, 2], [3]]))", "same length"),
        (
            "matrix.solve(matrix.zeros(0, 0), matrix.from_lists([[1]]))",
            "right-hand side",
        ),
        ("matrix.cholesky(matrix.zeros(2, 2))", "positive definite"),
        (
            "matrix.eigvals(matrix.from_lists([[0, -2], [2, 0]]))",
            "complex",
        ),
        ("covariance([1, 2], [3, \"x\"])", "item 1 is text"),
    ] {
        let error = fails_both(source);
        let message = error.message();
        assert!(
            message.to_lowercase().contains(&needle.to_lowercase()),
            "`{source}` should be refused mentioning `{needle}`, got: {message}"
        );
    }
}

#[test]
fn edge_statistics_and_matrix_operations_refuse_bad_input() {
    for (source, needle) in [
        ("covariance([], [])", "covariance"),
        ("covariance([1, 2], [1])", "covariance"),
        ("covariance([1, 2], [1, 2, 3])", "same length"),
        ("covariance([1, \"x\"], [1, 2])", "item 1 is text"),
        ("spearman([], [])", "spearman"),
        ("spearman([1, 2], [1])", "same length"),
        ("spearman([1, 1, 1], [1, 2, 3])", "spearman"),
        ("spearman([1, 2], [5, 5])", "spearman"),
        ("z_scores([])", "z_scores"),
        ("z_scores([5, 5])", "z_scores"),
        ("z_scores([5])", "z_scores"),
        ("z_scores([1e308, 1e308])", "z_scores"),
        ("linear_regression([], [])", "linear_regression"),
        ("linear_regression([1, 2], [1])", "same length"),
        ("linear_regression([1, 1], [2, 3])", "linear_regression"),
        ("linear_regression([1], [2])", "at least two"),
        ("matrix.trace(matrix.from_lists([[1, 2]]))", "square"),
        ("matrix.trace([1, 2])", "Expected a matrix"),
        ("matrix.det(matrix.from_lists([[1, 2]]))", "square"),
        (
            "matrix.inv(matrix.from_lists([[1, 2], [2, 4]]))",
            "singular",
        ),
        ("matrix.inv(matrix.from_lists([[1, 2]]))", "square"),
        ("matrix.inv(matrix.identity(790))", "limit"),
        (
            "matrix.solve(matrix.from_lists([[1, 2], [2, 4]]), matrix.from_lists([[1], [2]]))",
            "singular",
        ),
        (
            "matrix.solve(matrix.from_lists([[1, 2]]), matrix.from_lists([[1]]))",
            "square",
        ),
        (
            "matrix.solve(matrix.from_lists([[1, 2], [3, 4]]), matrix.from_lists([[1]]))",
            "right-hand side",
        ),
        (
            "matrix.solve(matrix.from_lists([[1, 2], [3, 4]]), [1, 2, 3])",
            "right-hand side",
        ),
        (
            "matrix.cholesky(matrix.from_lists([[1, 2], [2, 1]]))",
            "positive definite",
        ),
        (
            "matrix.cholesky(matrix.from_lists([[1, 2], [0, 1]]))",
            "symmetric",
        ),
        ("matrix.cholesky(matrix.from_lists([[1, 2]]))", "square"),
        ("matrix.eigvals(matrix.from_lists([[1, 2]]))", "square"),
        (
            "matrix.eigvals(matrix.from_lists([[0, -1], [1, 0]]))",
            "complex",
        ),
        (
            "matrix.eigvals(matrix.from_lists([[0, -1, 0], [1, 0, 0], [0, 0, 2]]))",
            "complex",
        ),
        ("matrix.eigvals(matrix.identity(136))", "limit"),
        ("matrix.svd(matrix.zeros(257, 257))", "limit"),
        (
            "matrix.dot(matrix.from_lists([[1, 2]]), matrix.from_lists([[1], [2]]))",
            "shapes",
        ),
        ("matrix.dot([1, 2], [1, 2, 3])", "same length"),
        (
            "matrix.det(matrix.from_lists([[1e200, 1e200], [1e200, -1e200]]))",
            "finite",
        ),
    ] {
        let error = fails_both(source);
        let message = error.message();
        assert!(
            message.to_lowercase().contains(&needle.to_lowercase()),
            "`{source}` should be refused mentioning `{needle}`, got: {message}"
        );
        assert!(
            !message.contains("Unknown function"),
            "`{source}` names a registered operation, got: {message}"
        );
    }
}

#[test]
fn edge_decompositions_name_the_operation_on_nonfinite_intermediates() {
    for (source, operation) in [
        (
            "matrix.det(matrix.from_lists([[1e200, 1e200], [1e200, -1e200]]))",
            "matrix.det",
        ),
        (
            "matrix.rank(matrix.from_lists([[1e308, 1e308], [-1e308, 1e308]]))",
            "matrix.rank",
        ),
        (
            "matrix.lu(matrix.from_lists([[1e308, 1e308], [-1e308, 1e308]]))",
            "matrix.lu",
        ),
        (
            "matrix.qr(matrix.from_lists([[1e308, 1e308], [1e308, -1e308]]))",
            "matrix.qr",
        ),
        (
            "matrix.cholesky(matrix.from_lists([[1e-300, 1e308], [1e308, 1e308]]))",
            "matrix.cholesky",
        ),
    ] {
        let error = fails_both(source);
        let message = error.message();
        assert!(
            message.contains(operation) && message.to_lowercase().contains("finite"),
            "`{source}` should name `{operation}` and a non-finite intermediate, got: {message}"
        );
    }
}

#[test]
fn edge_singleton_matrix_and_statistics_keep_their_answers() {
    let stats = list_numbers(&both("[mean([7]), variance([7]), standard_deviation([7])]"));
    assert_eq!(stats[0], 7.0, "singleton mean");
    assert_eq!(stats[1], 0.0, "singleton variance");
    assert_eq!(stats[2], 0.0, "singleton standard deviation");

    let singleton = both(
        r#"
set a to matrix.from_lists([[5]])
set inv to matrix.inv(a)
set sol to matrix.solve(a, [10])
[
    matrix.det(a),
    matrix.trace(a),
    matrix.norm(a),
    matrix.rank(a),
    matrix.to_lists(inv)[0][0],
    sol[0],
    matrix.eigvals(a)[0],
    matrix.to_lists(matrix.cholesky(matrix.from_lists([[9]])))[0][0],
]
"#,
    );
    let numbers = list_numbers(&singleton);
    assert_eq!(numbers[0], 5.0, "singleton determinant");
    assert_eq!(numbers[1], 5.0, "singleton trace");
    assert_eq!(numbers[2], 5.0, "singleton norm");
    assert_eq!(numbers[3], 1.0, "singleton rank");
    assert_close(numbers[4], 0.2, 1e-12, "singleton inverse");
    assert_eq!(numbers[5], 2.0, "singleton solve");
    assert_eq!(numbers[6], 5.0, "singleton eigenvalue");
    assert_eq!(numbers[7], 3.0, "singleton Cholesky factor");
}

#[test]
fn edge_diagonal_matrix_decompositions_reconstruct_and_sort() {
    let value = both(
        r#"
set a to matrix.from_lists([[4, 0, 0], [0, 1, 0], [0, 0, 9]])
set lu to matrix.lu(a)
set qr to matrix.qr(a)
set svd to matrix.svd(a)
set l to matrix.cholesky(a)
[
    matrix.to_lists(matrix.matmul(matrix.transpose(lu.P), matrix.matmul(lu.L, lu.U))),
    matrix.to_lists(matrix.matmul(qr.Q, qr.R)),
    matrix.to_lists(matrix.matmul(svd.U, matrix.matmul(svd.S, svd.Vt))),
    matrix.to_lists(svd.S),
    matrix.eigvals(a),
    matrix.to_lists(matrix.matmul(l, matrix.transpose(l))),
]
"#,
    );
    let ValueKind::List(parts) = value.kind() else {
        panic!("diagonal decompositions should answer lists: {value:?}");
    };
    let diagonal = [
        &[4.0, 0.0, 0.0][..],
        &[0.0, 1.0, 0.0][..],
        &[0.0, 0.0, 9.0][..],
    ];
    for (index, part) in parts.iter().take(3).enumerate() {
        assert_rows_close(
            &matrix_rows(part),
            &diagonal,
            1e-9,
            &format!("diagonal reconstruction {index}"),
        );
    }
    let expected_s = [
        &[9.0, 0.0, 0.0][..],
        &[0.0, 4.0, 0.0][..],
        &[0.0, 0.0, 1.0][..],
    ];
    assert_rows_close(
        &matrix_rows(&parts[3]),
        &expected_s,
        1e-9,
        "descending singular values",
    );
    let eigenvalues = list_numbers(&parts[4]);
    assert_eq!(
        eigenvalues,
        vec![1.0, 4.0, 9.0],
        "symmetric eigenvalues are sorted ascending"
    );
    assert_rows_close(
        &matrix_rows(&parts[5]),
        &diagonal,
        1e-9,
        "Cholesky reconstruction on a diagonal matrix",
    );
}

#[test]
fn edge_determinant_of_f64_max_keeps_the_largest_finite_answer() {
    let largest = number("matrix.det(matrix.from_lists([[1.7976931348623157e308]]))");
    assert_eq!(
        largest,
        f64::MAX,
        "a singleton f64::MAX determinant must not collapse to zero"
    );
    let negative = number("matrix.det(matrix.from_lists([[-1.7976931348623157e308]]))");
    assert_eq!(
        negative,
        -f64::MAX,
        "a negative singleton f64::MAX determinant must keep its sign and magnitude"
    );
    let diagonal = number("matrix.det(matrix.from_lists([[1.7976931348623157e308, 0], [0, 1]]))");
    assert_eq!(
        diagonal,
        f64::MAX,
        "an f64::MAX elimination pivot must keep the diagonal determinant"
    );
}

#[test]
fn edge_svd_work_limits_accept_wide_small_matrices_and_refuse_tall_ones() {
    let value = both("matrix.shape(matrix.svd(matrix.zeros(2, 257)).S)");
    assert_eq!(
        list_numbers(&value),
        vec![2.0, 2.0],
        "a 2x257 thin SVD only performs work proportional to the 2-row short side"
    );
    let error = fails_both("matrix.svd(matrix.zeros(1000, 80))");
    let message = error.message();
    assert!(
        message.contains("1000 by 80") && message.contains("500000000"),
        "a tall over-limit SVD must name its shape and the multiply-add limit, got: {message}"
    );
}

#[test]
fn edge_singleton_and_diagonal_bad_inputs_produce_clean_failures() {
    for source in [
        "matrix.det(matrix.from_lists([[5, 1]]))",
        "matrix.inv(matrix.from_lists([[0]]))",
        "matrix.solve(matrix.from_lists([[0]]), [1])",
        "matrix.cholesky(matrix.from_lists([[-1]]))",
        "matrix.qr(matrix.from_lists([[1, 2], [3]]))",
        "matrix.lu(matrix.from_lists([[1, 2, 3]]))",
        "matrix.eigvals(matrix.from_lists([[0, -1], [1, 0]]))",
        "covariance([1], [2, 3])",
        "covariance([2], [4])",
        "spearman([2], [4])",
        "linear_regression([1], [2])",
        "z_scores([4])",
    ] {
        let result = redblue::run_source_value(source);
        assert!(
            result.is_err(),
            "`{source}` must produce a clean error instead of a value"
        );
        fails_both(source);
    }
}
