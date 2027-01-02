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
        ("matrix.svd(matrix.zeros(2, 257))", "limit"),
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
