use ndarray::Array2;

use crate::error::{Error, Result, Span};
use crate::value::{Fields, Value, ValueKind, ValueKindOption};

pub const OBJECT_NAME: &str = "matrix";
const ROWS_FIELD: &str = "rows";
const COLS_FIELD: &str = "cols";
const DATA_FIELD: &str = "data";
const MAX_ELEMENTS: usize = 1_000_000;
/// The most scalar multiply-adds one `matrix.matmul` call may ask for.
///
/// The element ceiling bounds storage, not work: two 1,000 by 1,000 operands
/// are each exactly at the element limit and their product needs a billion
/// multiply-adds. The guard runs before the kernel, so a program cannot turn a
/// small amount of source into an unbounded native loop.
const MAX_MULTIPLY_ADDS: u128 = 500_000_000;
/// The most Jacobi sweeps a symmetric eigendecomposition or SVD runs.
const JACOBI_MAX_SWEEPS: usize = 100;
/// The most shifted-QR iterations allowed per matrix row.
const QR_ITERATIONS_PER_ROW: usize = 200;

pub fn is_matrix(name: &str, fields: &Fields) -> bool {
    name == OBJECT_NAME
        && fields.contains_key(ROWS_FIELD)
        && fields.contains_key(COLS_FIELD)
        && fields.contains_key(DATA_FIELD)
}

pub fn is_matrix_value(value: &Value) -> bool {
    matches!((value).kind(), ValueKind::Object(object) if is_matrix(&object.name, &object.fields))
}

fn failure(span: Span, message: impl Into<String>) -> Error {
    Error::Runtime(message.into(), span)
}

fn shape_text(rows: usize, cols: usize) -> String {
    format!("[{rows}, {cols}]")
}

fn whole(span: Span, value: &Value, what: &str) -> Result<usize> {
    match (value).kind() {
        ValueKind::Number(n)
            if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= usize::MAX as f64 =>
        {
            Ok(n as usize)
        }
        ValueKind::Number(n) => Err(failure(
            span,
            format!(
                "{what} must be a whole number of at least 0, got {}",
                Value::Number(n)
            ),
        )),
        other => Err(failure(
            span,
            format!("{what} must be a number, got {}", other.type_name()),
        )),
    }
}

fn element_count(span: Span, rows: usize, cols: usize) -> Result<usize> {
    if rows > MAX_ELEMENTS || cols > MAX_ELEMENTS {
        return Err(failure(
            span,
            format!(
                "A matrix of {rows} by {cols} has a dimension larger than the limit; the limit is {MAX_ELEMENTS}"
            ),
        ));
    }
    let elements = rows.checked_mul(cols).ok_or_else(|| {
        failure(
            span,
            format!("A matrix of {rows} by {cols} is larger than this interpreter can hold"),
        )
    })?;
    if elements > MAX_ELEMENTS {
        return Err(failure(
            span,
            format!(
                "A matrix of {rows} by {cols} would have {elements} elements; the limit is {MAX_ELEMENTS}"
            ),
        ));
    }
    Ok(elements)
}

/// Refuses a product whose kernel work is past [`MAX_MULTIPLY_ADDS`].
///
/// The count is `rows(left) * columns(left) * columns(right)` — the number of
/// scalar multiply-adds a dense product performs — and it is checked before
/// `ndarray` starts, so the refusal costs no matrix work.
fn check_matmul_work(span: Span, left: &Array2<f64>, right: &Array2<f64>) -> Result<()> {
    let work = left.nrows() as u128 * left.ncols() as u128 * right.ncols() as u128;
    if work <= MAX_MULTIPLY_ADDS {
        return Ok(());
    }
    let (left_rows, left_cols) = left.dim();
    let (right_rows, right_cols) = right.dim();
    Err(failure(
        span,
        format!(
            "Cannot multiply matrices with shapes {} and {}: the product needs {work} multiply-adds, above the limit of {MAX_MULTIPLY_ADDS}",
            shape_text(left_rows, left_cols),
            shape_text(right_rows, right_cols)
        ),
    ))
}

fn finite_number(span: Span, value: &Value) -> Result<f64> {
    match (value).kind() {
        ValueKind::Number(n) if n.is_finite() => Ok(n),
        ValueKind::Number(n) => Err(failure(
            span,
            format!(
                "Matrix values must be finite numbers, got {}",
                Value::Number(n)
            ),
        )),
        other => Err(failure(
            span,
            format!("Matrix values must be numbers, got {}", other.type_name()),
        )),
    }
}

fn data_list(span: Span, fields: &Fields) -> Result<&Value> {
    fields
        .get(DATA_FIELD)
        .ok_or_else(|| failure(span, "The matrix has no data"))
}

fn decode_fields(span: Span, fields: &Fields) -> Result<Array2<f64>> {
    let rows = fields
        .get(ROWS_FIELD)
        .ok_or_else(|| failure(span, "The matrix has no row count"))
        .and_then(|value| whole(span, value, "The matrix row count"))?;
    let cols = fields
        .get(COLS_FIELD)
        .ok_or_else(|| failure(span, "The matrix has no column count"))
        .and_then(|value| whole(span, value, "The matrix column count"))?;
    let expected = element_count(span, rows, cols)?;
    let ValueKind::List(items) = (data_list(span, fields)?).kind() else {
        return Err(failure(span, "The matrix data is not a list"));
    };
    if items.len() != expected {
        return Err(failure(
            span,
            format!(
                "The matrix says it is {} but holds {} values",
                shape_text(rows, cols),
                items.len()
            ),
        ));
    }
    let mut flat = Vec::with_capacity(expected);
    for item in items.iter() {
        flat.push(finite_number(span, item)?);
    }
    Array2::from_shape_vec((rows, cols), flat)
        .map_err(|_| failure(span, "The matrix shape does not match its data"))
}

pub fn array_of(span: Span, value: &Value) -> Result<Array2<f64>> {
    match (value).kind() {
        ValueKind::Object(object) if is_matrix(&object.name, &object.fields) => {
            decode_fields(span, &object.fields)
        }
        other => Err(failure(
            span,
            format!("Expected a matrix, got {}", other.type_name()),
        )),
    }
}

pub fn value_of(span: Span, array: &Array2<f64>) -> Result<Value> {
    let (rows, cols) = array.dim();
    let mut data = Vec::with_capacity(rows * cols);
    for number in array.iter() {
        if !number.is_finite() {
            return Err(failure(
                span,
                "A matrix operation produced a number that is not finite",
            ));
        }
        data.push(Value::Number(*number));
    }
    let mut fields = Fields::new();
    fields.insert(ROWS_FIELD.to_string(), Value::Number(rows as f64));
    fields.insert(COLS_FIELD.to_string(), Value::Number(cols as f64));
    fields.insert(DATA_FIELD.to_string(), Value::list(data));
    Ok(Value::object(OBJECT_NAME.to_string(), fields))
}

/// Properties a matrix exposes beyond its stored fields.
///
/// A Cholesky factor `L` answers `.L` as the factor itself and `.U` as its
/// transpose. They are computed from the matrix data rather than stored as
/// extra fields, so a matrix holding the same entries compares and serialises
/// identically regardless of which operation produced it.
pub fn property(span: Span, value: &Value, name: &str) -> Result<Option<Value>> {
    match name {
        "L" => {
            let array = array_of(span, value)?;
            value_of(span, &array).map(Some)
        }
        "U" => {
            let array = array_of(span, value)?;
            value_of(span, &array.t().to_owned()).map(Some)
        }
        _ => Ok(None),
    }
}

fn record(fields: Vec<(&str, Value)>) -> Value {
    let mut map = Fields::new();
    for (name, value) in fields {
        map.insert(name.to_string(), value);
    }
    Value::record(map)
}

fn max_abs_of(array: &Array2<f64>) -> f64 {
    let mut scale = 0.0f64;
    for value in array.iter() {
        if value.is_nan() {
            return f64::NAN;
        }
        let magnitude = value.abs();
        if magnitude > scale {
            scale = magnitude;
        }
    }
    scale
}

fn require_square(span: Span, function: &str, array: &Array2<f64>) -> Result<usize> {
    let (rows, cols) = array.dim();
    if rows != cols {
        return Err(failure(
            span,
            format!(
                "{function} requires a square matrix, but got shape {}",
                shape_text(rows, cols)
            ),
        ));
    }
    Ok(rows)
}

fn check_work(span: Span, function: &str, shape: String, work: u128) -> Result<()> {
    if work > MAX_MULTIPLY_ADDS {
        return Err(failure(
            span,
            format!(
                "{function} on a {shape} matrix needs up to {work} multiply-adds, above the limit of {MAX_MULTIPLY_ADDS}"
            ),
        ));
    }
    Ok(())
}

fn check_cubic_work(span: Span, function: &str, size: usize) -> Result<()> {
    let work = size as u128 * size as u128 * size as u128;
    check_work(span, function, format!("{size} by {size}"), work)
}

fn check_solve_work(span: Span, function: &str, size: usize, right_columns: usize) -> Result<()> {
    let n = size as u128;
    let cubic = n.saturating_mul(n).saturating_mul(n);
    let right = n.saturating_mul(n).saturating_mul(right_columns as u128);
    check_work(
        span,
        function,
        format!("{size} by {size}"),
        cubic.saturating_add(right),
    )
}

fn check_iterative_cubic_work(span: Span, function: &str, size: usize, factor: u128) -> Result<()> {
    let cubic = size as u128 * size as u128 * size as u128;
    check_work(
        span,
        function,
        format!("{size} by {size}"),
        cubic.saturating_mul(factor),
    )
}

fn check_svd_work(span: Span, function: &str, rows: usize, cols: usize) -> Result<()> {
    // One-sided Jacobi runs on the taller-than-wide orientation. Each sweep
    // touches `short` columns pairwise across `long` rows, so its work is
    // `long * short * short` rather than a function of the columns alone.
    let long = rows.max(cols) as u128;
    let short = rows.min(cols) as u128;
    let gram = long.saturating_mul(short).saturating_mul(short);
    let jacobi = gram.saturating_mul(JACOBI_MAX_SWEEPS as u128);
    check_work(
        span,
        function,
        format!("{rows} by {cols}"),
        gram.saturating_add(jacobi),
    )
}

fn overflow_safe_scale(max_abs: f64) -> f64 {
    if !max_abs.is_finite() || max_abs <= 1e150 {
        return 1.0;
    }
    let exponent = (max_abs.log2().ceil() as i32).min(1023);
    2f64.powi(exponent)
}

/// A power-of-two scale that brings a huge eigvals input down to the largest
/// finite magnitude the shifted-QR arithmetic can square without overflowing,
/// while keeping eigenvalues out of the subnormal range.
///
/// Dividing by a power of two is exact in binary floating point. Eigenvalues
/// scale linearly, so the reduction runs on the scaled matrix and the answers
/// are multiplied back afterwards.
fn eigvals_scale(max_abs: f64) -> f64 {
    if !max_abs.is_finite() || max_abs <= 1e150 {
        return 1.0;
    }
    let exponent = ((max_abs / 1e150).log2().ceil() as i32).clamp(1, 1023);
    2f64.powi(exponent)
}

fn vector_norm(values: &[f64]) -> f64 {
    let scale = values
        .iter()
        .fold(0.0f64, |scale, value| scale.max(value.abs()));
    if scale == 0.0 {
        return 0.0;
    }
    let sum: f64 = values
        .iter()
        .map(|value| {
            let ratio = value / scale;
            ratio * ratio
        })
        .sum();
    scale * sum.sqrt()
}

fn array_norm(array: &Array2<f64>) -> f64 {
    let scale = max_abs_of(array);
    if scale == 0.0 {
        return 0.0;
    }
    let sum: f64 = array
        .iter()
        .map(|value| {
            let ratio = value / scale;
            ratio * ratio
        })
        .sum();
    scale * sum.sqrt()
}

/// Solves `a * x = b` by Gaussian elimination with partial pivoting.
fn solve_system(
    span: Span,
    function: &str,
    a: &Array2<f64>,
    b: &Array2<f64>,
) -> Result<Array2<f64>> {
    let n = a.nrows();
    let right_columns = b.ncols();
    if n == 0 {
        return Ok(b.clone());
    }
    let scale = max_abs_of(a);
    if scale == 0.0 {
        return Err(failure(
            span,
            format!("{function} requires a non-singular matrix, but the matrix is singular"),
        ));
    }
    let mut a = a.clone();
    let mut b = b.clone();
    let not_finite = || {
        failure(
            span,
            format!(
                "{function} produced a solution that is not finite; the matrix is singular or too ill-conditioned to solve"
            ),
        )
    };
    for column in 0..n {
        let mut pivot_row = column;
        let mut pivot_size = a[[column, column]].abs();
        for row in (column + 1)..n {
            let candidate = a[[row, column]].abs();
            if candidate > pivot_size {
                pivot_size = candidate;
                pivot_row = row;
            }
        }
        if pivot_size == 0.0 || !pivot_size.is_finite() {
            return Err(failure(
                span,
                format!("{function} requires a non-singular matrix, but the matrix is singular"),
            ));
        }
        if pivot_row != column {
            for j in 0..n {
                let temporary = a[[column, j]];
                a[[column, j]] = a[[pivot_row, j]];
                a[[pivot_row, j]] = temporary;
            }
            for j in 0..right_columns {
                let temporary = b[[column, j]];
                b[[column, j]] = b[[pivot_row, j]];
                b[[pivot_row, j]] = temporary;
            }
        }
        let pivot = a[[column, column]];
        if pivot == 0.0 || !pivot.is_finite() {
            return Err(failure(
                span,
                format!("{function} requires a non-singular matrix, but the matrix is singular"),
            ));
        }
        for row in (column + 1)..n {
            let factor = a[[row, column]] / pivot;
            if factor == 0.0 {
                continue;
            }
            if !factor.is_finite() {
                return Err(not_finite());
            }
            a[[row, column]] = 0.0;
            for j in (column + 1)..n {
                let updated = a[[row, j]] - factor * a[[column, j]];
                if !updated.is_finite() {
                    return Err(not_finite());
                }
                a[[row, j]] = updated;
            }
            for j in 0..right_columns {
                let updated = b[[row, j]] - factor * b[[column, j]];
                if !updated.is_finite() {
                    return Err(not_finite());
                }
                b[[row, j]] = updated;
            }
        }
    }
    for row in (0..n).rev() {
        let pivot = a[[row, row]];
        if pivot == 0.0 || !pivot.is_finite() {
            return Err(failure(
                span,
                format!("{function} requires a non-singular matrix, but the matrix is singular"),
            ));
        }
        for column in 0..right_columns {
            let mut value = b[[row, column]];
            for j in (row + 1)..n {
                value -= a[[row, j]] * b[[j, column]];
            }
            let solved = value / pivot;
            if !solved.is_finite() {
                return Err(not_finite());
            }
            b[[row, column]] = solved;
        }
    }
    Ok(b)
}

/// Splits a finite non-zero value into a mantissa with magnitude in `[1, 2)`
/// and a power-of-two exponent, lifting subnormals first so `log2` is finite.
fn split_power_of_two(value: f64) -> (f64, i32) {
    let abs = value.abs();
    if abs == 0.0 {
        return (value, 0);
    }
    let (scaled, offset) = if abs < f64::MIN_POSITIVE {
        (value * 2f64.powi(52), -52)
    } else {
        (value, 0)
    };
    let mut exponent = scaled.abs().log2().floor() as i32;
    // `log2(f64::MAX)` rounds up to 1024, and `2f64.powi(1024)` overflows to
    // infinity, which would turn the largest finite values into a zero
    // mantissa. Clamp to the largest finite binary exponent first.
    if exponent > 1023 {
        exponent = 1023;
    }
    let mut mantissa = scaled / 2f64.powi(exponent);
    if mantissa.abs() >= 2.0 {
        mantissa *= 0.5;
        exponent += 1;
    } else if mantissa.abs() < 1.0 {
        mantissa *= 2.0;
        exponent -= 1;
    }
    (mantissa, exponent + offset)
}

/// Rebuilds `mantissa * 2^exponent`, refusing only when the finite result
/// range is genuinely exceeded.
fn restore_power_of_two(mantissa: f64, exponent: i32) -> Option<f64> {
    if mantissa == 0.0 {
        return Some(0.0);
    }
    if exponent > 1023 {
        return None;
    }
    if exponent < -1075 {
        return Some(0.0);
    }
    let mut result = mantissa;
    if exponent >= 0 {
        result *= 2f64.powi(exponent);
    } else {
        let mut remaining = exponent;
        while remaining < 0 {
            let step = (-remaining).min(1022);
            result *= 2f64.powi(-step);
            remaining += step;
        }
    }
    result.is_finite().then_some(result)
}

fn determinant_of(span: Span, function: &str, a: &Array2<f64>) -> Result<f64> {
    let n = a.nrows();
    if n == 0 {
        return Ok(1.0);
    }
    let not_finite = || {
        failure(
            span,
            format!("{function} produced a number that is not finite"),
        )
    };
    let scale = max_abs_of(a);
    if !scale.is_finite() {
        return Err(not_finite());
    }
    if scale == 0.0 {
        return Ok(0.0);
    }
    let mut work = a.clone();
    // Accumulate the pivot product as a mantissa/exponent pair so a finite
    // determinant never overflows or underflows an intermediate product.
    let mut mantissa = 1.0f64;
    let mut exponent = 0i32;
    for column in 0..n {
        let mut pivot_row = column;
        let mut pivot_size = work[[column, column]].abs();
        for row in (column + 1)..n {
            let candidate = work[[row, column]].abs();
            if candidate > pivot_size {
                pivot_size = candidate;
                pivot_row = row;
            }
        }
        if !pivot_size.is_finite() {
            return Err(not_finite());
        }
        if pivot_size == 0.0 {
            return Ok(0.0);
        }
        if pivot_row != column {
            for j in 0..n {
                let temporary = work[[column, j]];
                work[[column, j]] = work[[pivot_row, j]];
                work[[pivot_row, j]] = temporary;
            }
            mantissa = -mantissa;
        }
        let pivot = work[[column, column]];
        if !pivot.is_finite() {
            return Err(not_finite());
        }
        let (pivot_mantissa, pivot_exponent) = split_power_of_two(pivot);
        mantissa *= pivot_mantissa;
        exponent = exponent.saturating_add(pivot_exponent);
        if mantissa.abs() >= 2.0 {
            mantissa *= 0.5;
            exponent = exponent.saturating_add(1);
        }
        for row in (column + 1)..n {
            let factor = work[[row, column]] / pivot;
            if !factor.is_finite() {
                return Err(not_finite());
            }
            work[[row, column]] = 0.0;
            for j in (column + 1)..n {
                let updated = work[[row, j]] - factor * work[[column, j]];
                if !updated.is_finite() {
                    return Err(not_finite());
                }
                work[[row, j]] = updated;
            }
        }
    }
    restore_power_of_two(mantissa, exponent).ok_or_else(not_finite)
}

fn rank_of(span: Span, function: &str, a: &Array2<f64>) -> Result<f64> {
    let (rows, cols) = a.dim();
    if rows == 0 || cols == 0 {
        return Ok(0.0);
    }
    let not_finite = || {
        failure(
            span,
            format!("{function} produced a number that is not finite"),
        )
    };
    let scale = max_abs_of(a);
    if !scale.is_finite() {
        return Err(not_finite());
    }
    if scale == 0.0 {
        return Ok(0.0);
    }
    let dimension = rows.max(cols) as f64;
    let tolerance = scale * f64::EPSILON * dimension * 16.0;
    let mut work = a.clone();
    let mut rank = 0;
    for column in 0..cols {
        if rank >= rows {
            break;
        }
        let mut pivot_row = rank;
        let mut pivot_size = work[[rank, column]].abs();
        for row in (rank + 1)..rows {
            let candidate = work[[row, column]].abs();
            if candidate > pivot_size {
                pivot_size = candidate;
                pivot_row = row;
            }
        }
        if !pivot_size.is_finite() {
            return Err(not_finite());
        }
        if pivot_size <= tolerance {
            continue;
        }
        if pivot_row != rank {
            for j in 0..cols {
                let temporary = work[[rank, j]];
                work[[rank, j]] = work[[pivot_row, j]];
                work[[pivot_row, j]] = temporary;
            }
        }
        let pivot = work[[rank, column]];
        for row in (rank + 1)..rows {
            let factor = work[[row, column]] / pivot;
            if factor == 0.0 {
                continue;
            }
            if !factor.is_finite() {
                return Err(not_finite());
            }
            work[[row, column]] = 0.0;
            for j in (column + 1)..cols {
                let updated = work[[row, j]] - factor * work[[rank, j]];
                if !updated.is_finite() {
                    return Err(not_finite());
                }
                work[[row, j]] = updated;
            }
        }
        rank += 1;
    }
    Ok(rank as f64)
}

fn lu_decomposition(
    span: Span,
    function: &str,
    a: &Array2<f64>,
) -> Result<(Array2<f64>, Array2<f64>, Array2<f64>)> {
    let n = a.nrows();
    let not_finite = || {
        failure(
            span,
            format!("{function} produced a number that is not finite"),
        )
    };
    let mut upper = a.clone();
    let mut lower = Array2::<f64>::zeros((n, n));
    let mut permutation = Array2::<f64>::eye(n);
    for column in 0..n {
        let mut pivot_row = column;
        let mut pivot_size = upper[[column, column]].abs();
        for row in (column + 1)..n {
            let candidate = upper[[row, column]].abs();
            if candidate > pivot_size {
                pivot_size = candidate;
                pivot_row = row;
            }
        }
        if !pivot_size.is_finite() {
            return Err(not_finite());
        }
        if pivot_row != column {
            for j in 0..n {
                let temporary = upper[[column, j]];
                upper[[column, j]] = upper[[pivot_row, j]];
                upper[[pivot_row, j]] = temporary;

                let temporary = lower[[column, j]];
                lower[[column, j]] = lower[[pivot_row, j]];
                lower[[pivot_row, j]] = temporary;

                let temporary = permutation[[column, j]];
                permutation[[column, j]] = permutation[[pivot_row, j]];
                permutation[[pivot_row, j]] = temporary;
            }
        }
        lower[[column, column]] = 1.0;
        let pivot = upper[[column, column]];
        if pivot == 0.0 {
            continue;
        }
        if !pivot.is_finite() {
            return Err(not_finite());
        }
        for row in (column + 1)..n {
            let factor = upper[[row, column]] / pivot;
            if !factor.is_finite() {
                return Err(not_finite());
            }
            lower[[row, column]] = factor;
            upper[[row, column]] = 0.0;
            for j in (column + 1)..n {
                let updated = upper[[row, j]] - factor * upper[[column, j]];
                if !updated.is_finite() {
                    return Err(not_finite());
                }
                upper[[row, j]] = updated;
            }
        }
    }
    Ok((permutation, lower, upper))
}

fn qr_decomposition(
    span: Span,
    function: &str,
    a: &Array2<f64>,
) -> Result<(Array2<f64>, Array2<f64>)> {
    let (rows, cols) = a.dim();
    let not_finite = || {
        failure(
            span,
            format!("{function} produced a number that is not finite"),
        )
    };
    let mut r = a.clone();
    let mut q = Array2::<f64>::eye(rows);
    let steps = rows.min(cols);
    for step in 0..steps {
        let length = rows - step;
        let mut x = Vec::with_capacity(length);
        for i in 0..length {
            x.push(r[[step + i, step]]);
        }
        let norm = vector_norm(&x);
        if !norm.is_finite() {
            return Err(not_finite());
        }
        if norm == 0.0 {
            continue;
        }
        let first = x[0];
        let alpha = if first >= 0.0 { -norm } else { norm };
        let mut v = x;
        v[0] -= alpha;
        let v_scale = v.iter().fold(0.0f64, |scale, value| scale.max(value.abs()));
        if !v_scale.is_finite() {
            return Err(not_finite());
        }
        if v_scale == 0.0 {
            continue;
        }
        for value in &mut v {
            *value /= v_scale;
        }
        let v_squared: f64 = v.iter().map(|value| value * value).sum();
        if !v_squared.is_finite() {
            return Err(not_finite());
        }
        if v_squared == 0.0 {
            continue;
        }
        for col in step..cols {
            let dot: f64 = (0..length).map(|i| v[i] * r[[step + i, col]]).sum();
            if !dot.is_finite() {
                return Err(not_finite());
            }
            let factor = 2.0 * dot / v_squared;
            if !factor.is_finite() {
                return Err(not_finite());
            }
            for i in 0..length {
                let updated = r[[step + i, col]] - factor * v[i];
                if !updated.is_finite() {
                    return Err(not_finite());
                }
                r[[step + i, col]] = updated;
            }
        }
        for row in 0..rows {
            let dot: f64 = (0..length).map(|i| q[[row, step + i]] * v[i]).sum();
            if !dot.is_finite() {
                return Err(not_finite());
            }
            let factor = 2.0 * dot / v_squared;
            if !factor.is_finite() {
                return Err(not_finite());
            }
            for i in 0..length {
                let updated = q[[row, step + i]] - factor * v[i];
                if !updated.is_finite() {
                    return Err(not_finite());
                }
                q[[row, step + i]] = updated;
            }
        }
        r[[step, step]] = alpha;
        for i in (step + 1)..rows {
            r[[i, step]] = 0.0;
        }
    }
    Ok((q, r))
}

fn cholesky_decomposition(span: Span, function: &str, a: &Array2<f64>) -> Result<Array2<f64>> {
    let n = a.nrows();
    let not_finite = || {
        failure(
            span,
            format!("{function} produced a number that is not finite"),
        )
    };
    let scale = max_abs_of(a);
    if !scale.is_finite() {
        return Err(not_finite());
    }
    let symmetry_tolerance = f64::EPSILON * n.max(1) as f64 * 64.0 * scale.max(f64::MIN_POSITIVE);
    for row in 0..n {
        for col in (row + 1)..n {
            if (a[[row, col]] - a[[col, row]]).abs() > symmetry_tolerance {
                return Err(failure(
                    span,
                    format!("{function} requires a symmetric matrix"),
                ));
            }
        }
    }
    let mut lower = Array2::<f64>::zeros((n, n));
    for row in 0..n {
        for col in 0..=row {
            let mut sum = a[[row, col]];
            for k in 0..col {
                sum -= lower[[row, k]] * lower[[col, k]];
            }
            if !sum.is_finite() {
                return Err(not_finite());
            }
            if row == col {
                if sum <= 0.0 {
                    return Err(failure(
                        span,
                        format!("{function} requires a positive definite matrix"),
                    ));
                }
                let root = sum.sqrt();
                if !root.is_finite() {
                    return Err(not_finite());
                }
                lower[[row, col]] = root;
            } else {
                let diagonal = lower[[col, col]];
                if diagonal == 0.0 {
                    return Err(failure(
                        span,
                        format!("{function} requires a positive definite matrix"),
                    ));
                }
                if !diagonal.is_finite() {
                    return Err(not_finite());
                }
                let quotient = sum / diagonal;
                if !quotient.is_finite() {
                    return Err(not_finite());
                }
                lower[[row, col]] = quotient;
            }
        }
    }
    Ok(lower)
}

fn off_diagonal_max(work: &Array2<f64>) -> f64 {
    let n = work.nrows();
    let mut off_max = 0.0f64;
    for p in 0..n {
        for q in (p + 1)..n {
            off_max = off_max.max(work[[p, q]].abs());
        }
    }
    off_max
}

fn jacobi_eigen(span: Span, function: &str, a: &Array2<f64>) -> Result<(Vec<f64>, Array2<f64>)> {
    jacobi_eigen_with_sweeps(span, function, a, JACOBI_MAX_SWEEPS)
}

fn jacobi_eigen_with_sweeps(
    span: Span,
    function: &str,
    a: &Array2<f64>,
    max_sweeps: usize,
) -> Result<(Vec<f64>, Array2<f64>)> {
    let n = a.nrows();
    if n == 0 {
        return Ok((Vec::new(), Array2::<f64>::zeros((0, 0))));
    }
    check_iterative_cubic_work(span, function, n, JACOBI_MAX_SWEEPS as u128)?;
    let max_abs = max_abs_of(a);
    if !max_abs.is_finite() {
        return Err(failure(
            span,
            format!("{function} produced a number that is not finite"),
        ));
    }
    let scale = overflow_safe_scale(max_abs);
    let mut work = a.mapv(|value| value / scale);
    let mut vectors = Array2::<f64>::eye(n);
    let norm = max_abs_of(&work).max(f64::MIN_POSITIVE);
    let tolerance = f64::EPSILON * n as f64 * 8.0 * norm;
    let mut converged = false;
    for _ in 0..max_sweeps {
        if off_diagonal_max(&work) <= tolerance {
            converged = true;
            break;
        }
        for p in 0..n {
            for q in (p + 1)..n {
                let apq = work[[p, q]];
                if apq == 0.0 {
                    continue;
                }
                let app = work[[p, p]];
                let aqq = work[[q, q]];
                let tau = (aqq - app) / (2.0 * apq);
                let t = if tau >= 0.0 {
                    1.0 / (tau + (1.0 + tau * tau).sqrt())
                } else {
                    -1.0 / (-tau + (1.0 + tau * tau).sqrt())
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = t * c;
                for k in 0..n {
                    if k == p || k == q {
                        continue;
                    }
                    let akp = work[[k, p]];
                    let akq = work[[k, q]];
                    let new_kp = c * akp - s * akq;
                    let new_kq = s * akp + c * akq;
                    work[[k, p]] = new_kp;
                    work[[p, k]] = new_kp;
                    work[[k, q]] = new_kq;
                    work[[q, k]] = new_kq;
                }
                work[[p, p]] = c * c * app - 2.0 * s * c * apq + s * s * aqq;
                work[[q, q]] = s * s * app + 2.0 * s * c * apq + c * c * aqq;
                work[[p, q]] = 0.0;
                work[[q, p]] = 0.0;
                for k in 0..n {
                    let vkp = vectors[[k, p]];
                    let vkq = vectors[[k, q]];
                    vectors[[k, p]] = c * vkp - s * vkq;
                    vectors[[k, q]] = s * vkp + c * vkq;
                }
            }
        }
    }
    if !converged && off_diagonal_max(&work) <= tolerance {
        converged = true;
    }
    if !converged {
        return Err(failure(
            span,
            format!("{function} did not converge after {max_sweeps} sweeps"),
        ));
    }
    let mut eigenvalues = Vec::with_capacity(n);
    for i in 0..n {
        eigenvalues.push(work[[i, i]] * scale);
    }
    Ok((eigenvalues, vectors))
}

fn qr_shift_step(work: &mut Array2<f64>, size: usize, shift: f64) {
    let mut r = Array2::<f64>::zeros((size, size));
    for row in 0..size {
        for col in 0..size {
            r[[row, col]] = work[[row, col]];
        }
        r[[row, row]] -= shift;
    }
    let mut rotations = Vec::with_capacity(size.saturating_sub(1));
    for i in 0..size.saturating_sub(1) {
        let a = r[[i, i]];
        let b = r[[i + 1, i]];
        if b == 0.0 {
            rotations.push((1.0, 0.0));
            continue;
        }
        let norm = a.hypot(b);
        let c = a / norm;
        let s = b / norm;
        for j in 0..size {
            let upper = r[[i, j]];
            let lower = r[[i + 1, j]];
            r[[i, j]] = c * upper + s * lower;
            r[[i + 1, j]] = -s * upper + c * lower;
        }
        rotations.push((c, s));
    }
    for (i, &(c, s)) in rotations.iter().enumerate().take(size.saturating_sub(1)) {
        for row in 0..size {
            let left = r[[row, i]];
            let right = r[[row, i + 1]];
            r[[row, i]] = c * left + s * right;
            r[[row, i + 1]] = -s * left + c * right;
        }
    }
    for row in 0..size {
        for col in 0..size {
            work[[row, col]] = r[[row, col]];
        }
        work[[row, row]] += shift;
    }
}

fn reduction_failure(span: Span, function: &str) -> Error {
    failure(
        span,
        format!(
            "{function} cannot reduce the matrix to Hessenberg form without a non-finite intermediate value"
        ),
    )
}

fn hessenberg_reduce(span: Span, function: &str, matrix: &Array2<f64>) -> Result<Array2<f64>> {
    let n = matrix.nrows();
    let mut h = matrix.clone();
    for k in 0..n.saturating_sub(2) {
        let length = n - k - 1;
        let mut x = Vec::with_capacity(length);
        for i in 0..length {
            x.push(h[[k + 1 + i, k]]);
        }
        let x_scale = x.iter().fold(0.0f64, |scale, value| scale.max(value.abs()));
        if !x_scale.is_finite() {
            return Err(reduction_failure(span, function));
        }
        if x_scale == 0.0 {
            continue;
        }
        let mut v: Vec<f64> = x.iter().map(|value| value / x_scale).collect();
        let scaled_norm = v.iter().map(|value| value * value).sum::<f64>().sqrt();
        if !scaled_norm.is_finite() {
            return Err(reduction_failure(span, function));
        }
        let alpha_scaled = if v[0] >= 0.0 {
            -scaled_norm
        } else {
            scaled_norm
        };
        let alpha = alpha_scaled * x_scale;
        if !alpha.is_finite() {
            return Err(reduction_failure(span, function));
        }
        v[0] -= alpha_scaled;
        let v_scale = v.iter().fold(0.0f64, |scale, value| scale.max(value.abs()));
        if v_scale == 0.0 {
            continue;
        }
        for value in &mut v {
            *value /= v_scale;
        }
        let v_squared: f64 = v.iter().map(|value| value * value).sum();
        if v_squared == 0.0 {
            continue;
        }
        if !v_squared.is_finite() {
            return Err(reduction_failure(span, function));
        }
        for col in 0..n {
            let dot: f64 = (0..length).map(|i| v[i] * h[[k + 1 + i, col]]).sum();
            let factor = 2.0 * dot / v_squared;
            if !factor.is_finite() {
                return Err(reduction_failure(span, function));
            }
            for i in 0..length {
                let updated = h[[k + 1 + i, col]] - factor * v[i];
                if !updated.is_finite() {
                    return Err(reduction_failure(span, function));
                }
                h[[k + 1 + i, col]] = updated;
            }
        }
        for row in 0..n {
            let dot: f64 = (0..length).map(|i| h[[row, k + 1 + i]] * v[i]).sum();
            let factor = 2.0 * dot / v_squared;
            if !factor.is_finite() {
                return Err(reduction_failure(span, function));
            }
            for i in 0..length {
                let updated = h[[row, k + 1 + i]] - factor * v[i];
                if !updated.is_finite() {
                    return Err(reduction_failure(span, function));
                }
                h[[row, k + 1 + i]] = updated;
            }
        }
        h[[k + 1, k]] = alpha;
        for i in (k + 2)..n {
            h[[i, k]] = 0.0;
        }
    }
    Ok(h)
}

fn eigvals_of(span: Span, function: &str, a: &Array2<f64>) -> Result<Vec<f64>> {
    let n = require_square(span, function, a)?;
    eigvals_of_with_iteration_limit(span, function, a, QR_ITERATIONS_PER_ROW * n.max(1))
}

fn restore_eigenvalues(
    span: Span,
    function: &str,
    values: Vec<f64>,
    scale: f64,
) -> Result<Vec<f64>> {
    values
        .into_iter()
        .map(|value| {
            let restored = value * scale;
            if restored.is_finite() {
                Ok(restored)
            } else {
                Err(failure(
                    span,
                    format!("{function} produced an eigenvalue that is not finite"),
                ))
            }
        })
        .collect()
}

fn eigvals_of_with_iteration_limit(
    span: Span,
    function: &str,
    a: &Array2<f64>,
    iteration_limit: usize,
) -> Result<Vec<f64>> {
    let n = require_square(span, function, a)?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let max_abs = max_abs_of(a);
    if !max_abs.is_finite() {
        return Err(failure(
            span,
            format!("{function} produced a number that is not finite"),
        ));
    }
    let scale = eigvals_scale(max_abs);
    let scaled = a.mapv(|value| value / scale);
    let symmetry_tolerance =
        f64::EPSILON * n as f64 * 64.0 * max_abs_of(&scaled).max(f64::MIN_POSITIVE);
    let mut symmetric = true;
    for row in 0..n {
        for col in (row + 1)..n {
            if (scaled[[row, col]] - scaled[[col, row]]).abs() > symmetry_tolerance {
                symmetric = false;
                break;
            }
        }
        if !symmetric {
            break;
        }
    }
    if symmetric {
        let (values, _) = jacobi_eigen(span, function, &scaled)?;
        let mut values = restore_eigenvalues(span, function, values, scale)?;
        values.sort_by(f64::total_cmp);
        return Ok(values);
    }
    if n == 2 {
        let a00 = scaled[[0, 0]];
        let a01 = scaled[[0, 1]];
        let a10 = scaled[[1, 0]];
        let a11 = scaled[[1, 1]];
        let discriminant = (a00 - a11) * (a00 - a11) + 4.0 * a01 * a10;
        if !discriminant.is_finite() {
            return Err(reduction_failure(span, function));
        }
        if discriminant < 0.0 {
            return Err(failure(
                span,
                format!(
                    "{function} found complex eigenvalues; only real eigenvalues are supported"
                ),
            ));
        }
        let root = discriminant.sqrt();
        let mut values = restore_eigenvalues(
            span,
            function,
            vec![(a00 + a11 + root) / 2.0, (a00 + a11 - root) / 2.0],
            scale,
        )?;
        values.sort_by(f64::total_cmp);
        return Ok(values);
    }
    let mut h = hessenberg_reduce(span, function, &scaled)?;
    let mut active = n;
    let mut eigenvalues = Vec::with_capacity(n);
    let mut iterations = 0usize;
    while active > 0 {
        if active == 1 {
            eigenvalues.push(h[[0, 0]]);
            break;
        }
        let subdiagonal = h[[active - 1, active - 2]].abs();
        let diagonal_scale = h[[active - 2, active - 2]].abs() + h[[active - 1, active - 1]].abs();
        let tolerance = f64::EPSILON * n as f64 * 32.0 * diagonal_scale.max(f64::MIN_POSITIVE);
        if subdiagonal <= tolerance {
            eigenvalues.push(h[[active - 1, active - 1]]);
            active -= 1;
            continue;
        }
        if active == 2 {
            let a00 = h[[0, 0]];
            let a01 = h[[0, 1]];
            let a10 = h[[1, 0]];
            let a11 = h[[1, 1]];
            let discriminant = (a00 - a11) * (a00 - a11) + 4.0 * a01 * a10;
            if !discriminant.is_finite() {
                return Err(reduction_failure(span, function));
            }
            if discriminant < 0.0 {
                return Err(failure(
                    span,
                    format!(
                        "{function} found complex eigenvalues; only real eigenvalues are supported"
                    ),
                ));
            }
            let root = discriminant.sqrt();
            eigenvalues.push((a00 + a11 + root) / 2.0);
            eigenvalues.push((a00 + a11 - root) / 2.0);
            break;
        }
        if iterations >= iteration_limit {
            return Err(failure(
                span,
                format!("{function} did not converge; the matrix may have complex eigenvalues"),
            ));
        }
        let a = h[[active - 2, active - 2]];
        let b = h[[active - 2, active - 1]];
        let c = h[[active - 1, active - 2]];
        let d = h[[active - 1, active - 1]];
        let discriminant = (a - d) * (a - d) + 4.0 * b * c;
        if !discriminant.is_finite() {
            return Err(reduction_failure(span, function));
        }
        let shift = if discriminant >= 0.0 {
            let root = discriminant.sqrt();
            let first = ((a + d) + root) / 2.0;
            let second = ((a + d) - root) / 2.0;
            if (first - d).abs() < (second - d).abs() {
                first
            } else {
                second
            }
        } else {
            d
        };
        if !shift.is_finite() {
            return Err(reduction_failure(span, function));
        }
        let mut block = Array2::<f64>::zeros((active, active));
        for row in 0..active {
            for col in 0..active {
                block[[row, col]] = h[[row, col]];
            }
        }
        qr_shift_step(&mut block, active, shift);
        for row in 0..active {
            for col in 0..active {
                let value = block[[row, col]];
                if !value.is_finite() {
                    return Err(reduction_failure(span, function));
                }
                h[[row, col]] = value;
            }
        }
        iterations += 1;
    }
    let mut eigenvalues = restore_eigenvalues(span, function, eigenvalues, scale)?;
    eigenvalues.sort_by(f64::total_cmp);
    Ok(eigenvalues)
}

fn svd_scale(max_abs: f64) -> f64 {
    if !max_abs.is_finite() || max_abs == 0.0 {
        return 1.0;
    }
    let exponent = (max_abs.log2().ceil() as i32).clamp(-1022, 1023);
    2f64.powi(exponent)
}

/// Computes the thin SVD of a `rows >= cols` matrix with one-sided Jacobi
/// rotations directly on the columns of `a`, never on the normal matrix
/// `A^T A` (which would square the condition number).
fn one_sided_jacobi_svd(
    span: Span,
    function: &str,
    a: &Array2<f64>,
    max_sweeps: usize,
) -> Result<(Vec<f64>, Array2<f64>, Array2<f64>)> {
    let (rows, cols) = a.dim();
    let not_finite = || {
        failure(
            span,
            format!("{function} produced a number that is not finite"),
        )
    };
    let mut b = a.clone();
    let mut v = Array2::<f64>::eye(cols);
    let tolerance = f64::EPSILON * cols.max(1) as f64 * 8.0;
    let mut converged = false;
    for _ in 0..max_sweeps {
        let mut rotated = false;
        for p in 0..cols {
            for q in (p + 1)..cols {
                let mut alpha = 0.0;
                let mut beta = 0.0;
                let mut gamma = 0.0;
                for row in 0..rows {
                    let bp = b[[row, p]];
                    let bq = b[[row, q]];
                    if !bp.is_finite() || !bq.is_finite() {
                        return Err(not_finite());
                    }
                    alpha += bp * bp;
                    beta += bq * bq;
                    gamma += bp * bq;
                }
                if !alpha.is_finite() || !beta.is_finite() || !gamma.is_finite() {
                    return Err(not_finite());
                }
                if alpha == 0.0 || beta == 0.0 || gamma == 0.0 {
                    continue;
                }
                if gamma.abs() <= tolerance * alpha.sqrt() * beta.sqrt() {
                    continue;
                }
                rotated = true;
                let zeta = (beta - alpha) / (2.0 * gamma);
                if !zeta.is_finite() {
                    return Err(not_finite());
                }
                let t = if zeta >= 0.0 {
                    1.0 / (zeta + zeta.hypot(1.0))
                } else {
                    -1.0 / (-zeta + (-zeta).hypot(1.0))
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = c * t;
                if !t.is_finite() || !c.is_finite() || !s.is_finite() {
                    return Err(not_finite());
                }
                for row in 0..rows {
                    let bp = b[[row, p]];
                    let bq = b[[row, q]];
                    let new_p = c * bp - s * bq;
                    let new_q = s * bp + c * bq;
                    if !new_p.is_finite() || !new_q.is_finite() {
                        return Err(not_finite());
                    }
                    b[[row, p]] = new_p;
                    b[[row, q]] = new_q;
                }
                for row in 0..cols {
                    let vp = v[[row, p]];
                    let vq = v[[row, q]];
                    let new_p = c * vp - s * vq;
                    let new_q = s * vp + c * vq;
                    if !new_p.is_finite() || !new_q.is_finite() {
                        return Err(not_finite());
                    }
                    v[[row, p]] = new_p;
                    v[[row, q]] = new_q;
                }
            }
        }
        if !rotated {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err(failure(
            span,
            format!("{function} did not converge after {max_sweeps} sweeps"),
        ));
    }
    let mut singular = Vec::with_capacity(cols);
    for col in 0..cols {
        let column: Vec<f64> = (0..rows).map(|row| b[[row, col]]).collect();
        let sum_squares: f64 = column.iter().map(|value| value * value).sum();
        let norm = if sum_squares.is_finite() && sum_squares > f64::MIN_POSITIVE {
            sum_squares.sqrt()
        } else {
            vector_norm(&column)
        };
        if !norm.is_finite() {
            return Err(not_finite());
        }
        singular.push(norm);
    }
    let mut order: Vec<usize> = (0..cols).collect();
    order.sort_by(|&left, &right| {
        singular[right]
            .partial_cmp(&singular[left])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(left.cmp(&right))
    });
    let mut sorted_singular = Vec::with_capacity(cols);
    let mut u = Array2::<f64>::zeros((rows, cols));
    let mut sorted_v = Array2::<f64>::zeros((cols, cols));
    for (new_col, &old_col) in order.iter().enumerate() {
        sorted_singular.push(singular[old_col]);
        for row in 0..cols {
            sorted_v[[row, new_col]] = v[[row, old_col]];
        }
        let norm = singular[old_col];
        if norm > 0.0 {
            let mut candidate: Vec<f64> = (0..rows).map(|row| b[[row, old_col]] / norm).collect();
            for previous in 0..new_col {
                let mut dot = 0.0;
                for row in 0..rows {
                    dot += candidate[row] * u[[row, previous]];
                }
                for row in 0..rows {
                    candidate[row] -= dot * u[[row, previous]];
                }
            }
            let candidate_norm = vector_norm(&candidate);
            if candidate_norm > 0.0 {
                for row in 0..rows {
                    u[[row, new_col]] = candidate[row] / candidate_norm;
                }
            }
        }
    }
    for col in 0..cols {
        let column: Vec<f64> = (0..rows).map(|row| u[[row, col]]).collect();
        if vector_norm(&column) > 0.0 {
            continue;
        }
        for basis in 0..rows {
            let mut candidate = vec![0.0; rows];
            candidate[basis] = 1.0;
            for previous in 0..col {
                let mut dot = 0.0;
                for row in 0..rows {
                    dot += candidate[row] * u[[row, previous]];
                }
                for row in 0..rows {
                    candidate[row] -= dot * u[[row, previous]];
                }
            }
            let norm = vector_norm(&candidate);
            if norm > 0.0 {
                for row in 0..rows {
                    u[[row, col]] = candidate[row] / norm;
                }
                break;
            }
        }
    }
    Ok((sorted_singular, u, sorted_v))
}

fn svd_value(span: Span, a: &Array2<f64>) -> Result<Value> {
    let (rows, cols) = a.dim();
    let k = rows.min(cols);
    let max_abs = max_abs_of(a);
    if !max_abs.is_finite() {
        return Err(failure(
            span,
            "matrix.svd produced a number that is not finite",
        ));
    }
    if max_abs == 0.0 {
        // Thin SVD shapes: U is rows x k, S is k x k, V is cols x k and
        // Vt is k x cols, so U * S * Vt is rows x cols and both U and V
        // carry orthonormal columns even when no singular value is non-zero.
        let mut u = Array2::<f64>::zeros((rows, k));
        for i in 0..k {
            u[[i, i]] = 1.0;
        }
        let mut v = Array2::<f64>::zeros((cols, k));
        for i in 0..k {
            v[[i, i]] = 1.0;
        }
        let u = value_of(span, &u)?;
        let s = value_of(span, &Array2::<f64>::zeros((k, k)))?;
        let vt = value_of(span, &v.t().to_owned())?;
        let v = value_of(span, &v)?;
        return Ok(record(vec![("U", u), ("S", s), ("V", v), ("Vt", vt)]));
    }
    let scale = svd_scale(max_abs);
    let scaled = a.mapv(|value| value / scale);
    let (mut singular, u, v) = if rows >= cols {
        one_sided_jacobi_svd(span, "matrix.svd", &scaled, JACOBI_MAX_SWEEPS)?
    } else {
        let transposed = scaled.t().to_owned();
        let (values, ut, vt) =
            one_sided_jacobi_svd(span, "matrix.svd", &transposed, JACOBI_MAX_SWEEPS)?;
        (values, vt, ut)
    };
    for value in &mut singular {
        let restored = *value * scale;
        if !restored.is_finite() {
            return Err(failure(
                span,
                "matrix.svd produced a singular value that is not finite",
            ));
        }
        *value = restored;
    }
    let mut s = Array2::<f64>::zeros((k, k));
    for i in 0..k {
        s[[i, i]] = singular[i];
    }
    let vt = v.t().to_owned();
    let u_value = value_of(span, &u)?;
    let s_value = value_of(span, &s)?;
    let v_value = value_of(span, &v)?;
    let vt_value = value_of(span, &vt)?;
    Ok(record(vec![
        ("U", u_value),
        ("S", s_value),
        ("V", v_value),
        ("Vt", vt_value),
    ]))
}

pub fn text(name: &str, fields: &Fields) -> Option<String> {
    if !is_matrix(name, fields) {
        return None;
    }
    let rows = match (fields.get(ROWS_FIELD)).kind() {
        Some(ValueKind::Number(n)) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 => n as usize,
        _ => return None,
    };
    let cols = match (fields.get(COLS_FIELD)).kind() {
        Some(ValueKind::Number(n)) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 => n as usize,
        _ => return None,
    };
    let Some(ValueKind::List(items)) = (fields.get(DATA_FIELD)).kind() else {
        return None;
    };
    if items.len() != rows.checked_mul(cols)? {
        return None;
    }
    let mut rendered = Vec::with_capacity(rows);
    for row in 0..rows {
        let start = row * cols;
        let line = items[start..start + cols]
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        rendered.push(format!("[{line}]"));
    }
    Some(format!(
        "matrix({}x{}, [{}])",
        rows,
        cols,
        rendered.join(", ")
    ))
}

fn dimensions(span: Span, args: &[Value], function: &str) -> Result<(usize, usize)> {
    let [rows, cols] = args else {
        return Err(failure(
            span,
            format!("{function} requires a row count and a column count"),
        ));
    };
    Ok((
        whole(span, rows, "The row count")?,
        whole(span, cols, "The column count")?,
    ))
}

fn two_matrices<'a>(
    span: Span,
    args: &'a [Value],
    function: &str,
) -> Result<(&'a Value, &'a Value)> {
    let [left, right] = args else {
        return Err(failure(span, format!("{function} requires two matrices")));
    };
    Ok((left, right))
}

fn same_shape(span: Span, function: &str, left: &Array2<f64>, right: &Array2<f64>) -> Result<()> {
    if left.dim() == right.dim() {
        return Ok(());
    }
    let (left_rows, left_cols) = left.dim();
    let (right_rows, right_cols) = right.dim();
    Err(failure(
        span,
        format!(
            "Cannot {function} matrices with shapes {} and {}",
            shape_text(left_rows, left_cols),
            shape_text(right_rows, right_cols)
        ),
    ))
}

fn index_of(span: Span, value: &Value, len: usize, what: &str) -> Result<usize> {
    let ValueKind::Number(n) = (value).kind() else {
        return Err(failure(span, format!("The {what} index must be a number")));
    };
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(failure(
            span,
            format!(
                "Index {} is out of bounds: the matrix has {} {}{}, so a {what} index must be a whole number",
                Value::Number(n),
                len,
                what,
                if len == 1 { "" } else { "s" }
            ),
        ));
    }
    let offset =
        if n < 0.0 { None } else { Some(n as i64) }.and_then(|offset| usize::try_from(offset).ok());
    match offset {
        Some(offset) if offset < len => Ok(offset),
        _ => Err(failure(
            span,
            format!(
                "Index {} is out of bounds: the matrix has {} {}{}",
                Value::Number(n),
                len,
                what,
                if len == 1 { "" } else { "s" }
            ),
        )),
    }
}

fn row_values(array: &Array2<f64>, row: usize) -> Value {
    let mut values = Vec::with_capacity(array.ncols());
    for col in 0..array.ncols() {
        values.push(Value::Number(array[[row, col]]));
    }
    Value::list(values)
}

fn compensated_sum<I>(numbers: I) -> Option<f64>
where
    I: IntoIterator<Item = f64>,
{
    let mut sum = 0.0;
    let mut correction = 0.0;
    for number in numbers {
        let next = sum + number;
        if !next.is_finite() {
            return None;
        }
        if sum.abs() >= number.abs() {
            correction += (sum - next) + number;
        } else {
            correction += (number - next) + sum;
        }
        sum = next;
    }
    let total = sum + correction;
    total.is_finite().then_some(total)
}

fn overflow_scale(count: usize) -> f64 {
    let exponent = count.max(1).next_power_of_two().trailing_zeros() + 1;
    2f64.powi(exponent as i32)
}

fn scaled_compensated_sum(array: &Array2<f64>, scale: f64) -> f64 {
    compensated_sum(array.iter().map(|number| number / scale))
        .unwrap_or_else(|| array.iter().map(|number| number / scale).sum())
}

fn sum_of(array: &Array2<f64>) -> f64 {
    if let Some(sum) = compensated_sum(array.iter().copied()) {
        return sum;
    }
    let scale = overflow_scale(array.len());
    scaled_compensated_sum(array, scale) * scale
}

fn mean_of(array: &Array2<f64>) -> f64 {
    let count = array.len() as f64;
    if let Some(sum) = compensated_sum(array.iter().copied()) {
        return sum / count;
    }
    let scale = overflow_scale(array.len());
    let scaled = scaled_compensated_sum(array, scale);
    let restored = scaled * scale;
    if restored.is_finite() {
        restored / count
    } else {
        (scaled / count) * scale
    }
}

/// The largest `rows * inner * cols` product that uses the small dense
/// dot kernel instead of `ndarray`'s vectorized matrix-multiply.
///
/// Back-to-back release measurements on the same machine put the crossover
/// between 4x4 (64 multiply-adds, where the contiguous kernel is 1.18x faster)
/// and 8x8 (512 multiply-adds, where `ndarray`'s dgemm is 1.87x faster).
const MAX_DENSE_DOT_MULTIPLIES: u128 = 64;

/// Elementwise binary operations supported by the matrix builtins.
#[derive(Clone, Copy)]
enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
}

fn dense_dot_eligible(rows: usize, inner: usize, cols: usize) -> bool {
    (rows as u128)
        .checked_mul(inner as u128)
        .and_then(|count| count.checked_mul(cols as u128))
        .is_some_and(|multiplies| multiplies <= MAX_DENSE_DOT_MULTIPLIES)
}

/// Multiplies a small row-major contiguous `rows x inner` array by an
/// `inner x cols` array.
///
/// This is used only below `MAX_DENSE_DOT_MULTIPLIES`, where avoiding
/// `ndarray`'s matrix-multiply setup is measurably faster. Larger products
/// stay on `left.dot(&right)` (matrixmultiply's vectorized dgemm). The
/// accumulation order for each output cell is `k = 0, 1, ...`, so the kernel
/// agrees with a hand-written scalar loop. `None` says the slices do not match
/// the shape they were handed or the product overflowed `usize`.
fn dense_dot(
    rows: usize,
    inner: usize,
    cols: usize,
    left: &[f64],
    right: &[f64],
) -> Option<Vec<f64>> {
    let left_len = rows.checked_mul(inner)?;
    let right_len = inner.checked_mul(cols)?;
    if left.len() != left_len || right.len() != right_len {
        return None;
    }
    let out_len = rows.checked_mul(cols)?;
    let mut out = vec![0.0; out_len];
    if inner == 0 || cols == 0 {
        return Some(out);
    }
    let mut left_rows = left.chunks_exact(inner);
    for out_row in out.chunks_mut(cols) {
        let Some(left_row) = left_rows.next() else {
            break;
        };
        for (right_row, &a) in right.chunks_exact(cols).zip(left_row) {
            for (cell, &b) in out_row.iter_mut().zip(right_row) {
                *cell += a * b;
            }
        }
    }
    Some(out)
}

#[cfg(target_arch = "x86_64")]
macro_rules! define_avx2_binary_in_place {
    ($name:ident, $intrinsic:ident, $op:tt) => {
        // SAFETY: the caller has checked `avx2` support and passed slices of
        // equal length; the loop never reads or writes past `left.len()`.
        #[target_feature(enable = "avx2")]
        unsafe fn $name(left: &mut [f64], right: &[f64]) {
            use std::arch::x86_64::*;

            debug_assert_eq!(left.len(), right.len());
            let len = left.len();
            let left_ptr = left.as_mut_ptr();
            let right_ptr = right.as_ptr();
            let mut index = 0usize;
            while index + 4 <= len {
                let l = _mm256_loadu_pd(left_ptr.add(index));
                let r = _mm256_loadu_pd(right_ptr.add(index));
                _mm256_storeu_pd(left_ptr.add(index), $intrinsic(l, r));
                index += 4;
            }
            while index < len {
                *left_ptr.add(index) = *left_ptr.add(index) $op *right_ptr.add(index);
                index += 1;
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
define_avx2_binary_in_place!(avx2_add_in_place, _mm256_add_pd, +);
#[cfg(target_arch = "x86_64")]
define_avx2_binary_in_place!(avx2_subtract_in_place, _mm256_sub_pd, -);
#[cfg(target_arch = "x86_64")]
define_avx2_binary_in_place!(avx2_multiply_in_place, _mm256_mul_pd, *);
#[cfg(target_arch = "x86_64")]
define_avx2_binary_in_place!(avx2_divide_in_place, _mm256_div_pd, /);

// SAFETY: the caller has checked `avx2` support; `factor` is a plain f64 and
// the loop never reads or writes past `values.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn avx2_scale_in_place(values: &mut [f64], factor: f64) {
    use std::arch::x86_64::*;

    let len = values.len();
    let ptr = values.as_mut_ptr();
    let broadcast = _mm256_set1_pd(factor);
    let mut index = 0usize;
    while index + 4 <= len {
        let value = _mm256_loadu_pd(ptr.add(index));
        _mm256_storeu_pd(ptr.add(index), _mm256_mul_pd(value, broadcast));
        index += 4;
    }
    while index < len {
        *ptr.add(index) *= factor;
        index += 1;
    }
}

/// Applies one elementwise operation in place over equal-length dense slices.
///
/// On x86_64 the vector loop uses AVX2 when runtime feature detection reports
/// it; elsewhere, and on x86_64 without AVX2, the scalar loop is the portable
/// fallback. `false` reports a length mismatch without touching `left`.
fn dense_binary_in_place(op: BinaryOp, left: &mut [f64], right: &[f64]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: `avx2` was detected at runtime and both slices have the
            // same length, checked above.
            unsafe {
                match op {
                    BinaryOp::Add => avx2_add_in_place(left, right),
                    BinaryOp::Subtract => avx2_subtract_in_place(left, right),
                    BinaryOp::Multiply => avx2_multiply_in_place(left, right),
                    BinaryOp::Divide => avx2_divide_in_place(left, right),
                }
            }
            return true;
        }
    }
    match op {
        BinaryOp::Add => {
            for (target, source) in left.iter_mut().zip(right) {
                *target += *source;
            }
        }
        BinaryOp::Subtract => {
            for (target, source) in left.iter_mut().zip(right) {
                *target -= *source;
            }
        }
        BinaryOp::Multiply => {
            for (target, source) in left.iter_mut().zip(right) {
                *target *= *source;
            }
        }
        BinaryOp::Divide => {
            for (target, source) in left.iter_mut().zip(right) {
                *target /= *source;
            }
        }
    }
    true
}

/// Multiplies every element of a dense numeric slice by `factor` in place.
fn dense_scale_in_place(values: &mut [f64], factor: f64) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: `avx2` was detected at runtime and the loop bounds keep
            // every pointer access inside `values`.
            unsafe { avx2_scale_in_place(values, factor) };
            return;
        }
    }
    for value in values {
        *value *= factor;
    }
}

/// Runs a binary elementwise op on two decoded matrices in place, reusing the
/// owned left buffer. Returns `false` if either matrix is not standard-layout
/// contiguous or their lengths disagree.
fn contiguous_binary_in_place(left: &mut Array2<f64>, right: &Array2<f64>, op: BinaryOp) -> bool {
    if left.shape() != right.shape() {
        return false;
    }
    let Some(left_values) = left.as_slice_mut() else {
        return false;
    };
    let Some(right_values) = right.as_slice() else {
        return false;
    };
    dense_binary_in_place(op, left_values, right_values)
}

/// Scales a decoded matrix in place, reusing its owned buffer. Returns `false`
/// if the matrix is not standard-layout contiguous.
fn contiguous_scale_in_place(array: &mut Array2<f64>, factor: f64) -> bool {
    let Some(values) = array.as_slice_mut() else {
        return false;
    };
    dense_scale_in_place(values, factor);
    true
}

fn contiguous_dot(span: Span, left: &Array2<f64>, right: &Array2<f64>) -> Result<Array2<f64>> {
    let left_values = left
        .as_slice()
        .ok_or_else(|| failure(span, "matrix.matmul requires contiguous matrix data"))?;
    let right_values = right
        .as_slice()
        .ok_or_else(|| failure(span, "matrix.matmul requires contiguous matrix data"))?;
    let product = dense_dot(
        left.nrows(),
        left.ncols(),
        right.ncols(),
        left_values,
        right_values,
    )
    .ok_or_else(|| failure(span, "matrix.matmul could not use the contiguous data"))?;
    Array2::from_shape_vec((left.nrows(), right.ncols()), product)
        .map_err(|_| failure(span, "matrix.matmul result does not match its shape"))
}

pub fn index_row(span: Span, value: &Value, index: &Value) -> Result<Value> {
    let array = array_of(span, value)?;
    let row = index_of(span, index, array.nrows(), "row")?;
    Ok(row_values(&array, row))
}

pub fn builtin(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    let operation = name
        .strip_prefix("matrix_")
        .map(|member| format!("matrix.{member}"))
        .unwrap_or_else(|| name.to_string());
    let result = match name {
        "matrix_zeros" => {
            let (rows, cols) = dimensions(span, args, name)?;
            element_count(span, rows, cols)?;
            value_of(span, &Array2::zeros((rows, cols)))?
        }
        "matrix_ones" => {
            let (rows, cols) = dimensions(span, args, name)?;
            element_count(span, rows, cols)?;
            value_of(span, &Array2::ones((rows, cols)))?
        }
        "matrix_identity" => {
            let [size] = args else {
                return Err(failure(span, format!("{name} requires one size")));
            };
            let size = whole(span, size, "The size")?;
            element_count(span, size, size)?;
            value_of(span, &Array2::eye(size))?
        }
        "matrix_from_lists" => {
            let kinds = Value::kinds(args);
            let [ValueKind::List(rows)] = kinds.as_slice() else {
                return Err(failure(span, format!("{name} requires a list of rows")));
            };
            if rows.is_empty() {
                value_of(span, &Array2::zeros((0, 0)))?
            } else {
                let mut cols = None;
                let mut flat = Vec::new();
                for (row_number, row) in rows.iter().enumerate() {
                    let ValueKind::List(values) = (row).kind() else {
                        return Err(failure(
                            span,
                            format!(
                                "Each matrix row must be a list, but row {row_number} is {}",
                                row.type_name()
                            ),
                        ));
                    };
                    match cols {
                        Some(width) if width != values.len() => {
                            return Err(failure(
                                span,
                                format!(
                                    "Matrix rows must all have the same length, but row 0 has {width} and row {row_number} has {}",
                                    values.len()
                                ),
                            ))
                        }
                        None => cols = Some(values.len()),
                        _ => {}
                    }
                    element_count(span, row_number + 1, values.len())?;
                    for value in values.iter() {
                        flat.push(finite_number(span, value)?);
                    }
                }
                let rows_count = rows.len();
                let cols_count = cols.unwrap_or(0);
                let array = Array2::from_shape_vec((rows_count, cols_count), flat)
                    .map_err(|_| failure(span, "The matrix rows do not form a rectangle"))?;
                value_of(span, &array)?
            }
        }
        "matrix_to_lists" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            let mut rows = Vec::with_capacity(array.nrows());
            for row in 0..array.nrows() {
                let mut values = Vec::with_capacity(array.ncols());
                for col in 0..array.ncols() {
                    values.push(Value::Number(array[[row, col]]));
                }
                rows.push(Value::list(values));
            }
            Value::list(rows)
        }
        "matrix_shape" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            let (rows, cols) = array.dim();
            Value::list(vec![Value::Number(rows as f64), Value::Number(cols as f64)])
        }
        "matrix_add" | "matrix_subtract" | "matrix_multiply" | "matrix_divide" => {
            let (left, right) = two_matrices(span, args, name)?;
            let mut left = array_of(span, left)?;
            let right = array_of(span, right)?;
            same_shape(span, name.trim_start_matches("matrix_"), &left, &right)?;
            let op = match name {
                "matrix_add" => BinaryOp::Add,
                "matrix_subtract" => BinaryOp::Subtract,
                "matrix_multiply" => BinaryOp::Multiply,
                _ => {
                    if right.iter().any(|number| *number == 0.0) {
                        return Err(failure(span, "Cannot divide by zero in a matrix"));
                    }
                    BinaryOp::Divide
                }
            };
            if !contiguous_binary_in_place(&mut left, &right, op) {
                return Err(failure(
                    span,
                    "A matrix elementwise operation requires contiguous matrix data",
                ));
            }
            value_of(span, &left)?
        }
        "matrix_scale" => {
            let [value, factor] = args else {
                return Err(failure(
                    span,
                    format!("{name} requires a matrix and a number"),
                ));
            };
            let mut array = array_of(span, value)?;
            let factor = finite_number(span, factor)?;
            if !contiguous_scale_in_place(&mut array, factor) {
                return Err(failure(
                    span,
                    "matrix.scale requires contiguous matrix data",
                ));
            }
            value_of(span, &array)?
        }
        "matrix_matmul" => {
            let (left, right) = two_matrices(span, args, name)?;
            let left = array_of(span, left)?;
            let right = array_of(span, right)?;
            if left.ncols() != right.nrows() {
                let (left_rows, left_cols) = left.dim();
                let (right_rows, right_cols) = right.dim();
                return Err(failure(
                    span,
                    format!(
                        "Cannot multiply matrices with shapes {} and {}",
                        shape_text(left_rows, left_cols),
                        shape_text(right_rows, right_cols)
                    ),
                ));
            }
            element_count(span, left.nrows(), right.ncols())?;
            check_matmul_work(span, &left, &right)?;
            let product = if dense_dot_eligible(left.nrows(), left.ncols(), right.ncols()) {
                contiguous_dot(span, &left, &right)?
            } else {
                left.dot(&right)
            };
            value_of(span, &product)?
        }
        "matrix_transpose" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            value_of(span, &array.t().to_owned())?
        }
        "matrix_sum" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            Value::number(sum_of(&array), span)?
        }
        "matrix_mean" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            if array.is_empty() {
                return Err(failure(span, "Cannot take the mean of an empty matrix"));
            }
            Value::number(mean_of(&array), span)?
        }
        "matrix_min" | "matrix_max" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            if array.is_empty() {
                return Err(failure(
                    span,
                    format!(
                        "Cannot take the {} of an empty matrix",
                        name.trim_start_matches("matrix_")
                    ),
                ));
            }
            let answer = if name == "matrix_min" {
                array.iter().copied().fold(f64::INFINITY, f64::min)
            } else {
                array.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            };
            Value::number(answer, span)?
        }
        "matrix_at" => {
            let [value, row, col] = args else {
                return Err(failure(
                    span,
                    format!("{name} requires a matrix, a row and a column"),
                ));
            };
            let array = array_of(span, value)?;
            let row = index_of(span, row, array.nrows(), "row")?;
            let col = index_of(span, col, array.ncols(), "column")?;
            Value::Number(array[[row, col]])
        }
        "matrix_row" | "matrix_column" => {
            let [value, index] = args else {
                return Err(failure(
                    span,
                    format!("{name} requires a matrix and an index"),
                ));
            };
            let array = array_of(span, value)?;
            if name == "matrix_row" {
                let row = index_of(span, index, array.nrows(), "row")?;
                row_values(&array, row)
            } else {
                let col = index_of(span, index, array.ncols(), "column")?;
                let mut values = Vec::with_capacity(array.nrows());
                for row in 0..array.nrows() {
                    values.push(Value::Number(array[[row, col]]));
                }
                Value::list(values)
            }
        }
        "matrix_dot" => {
            let [left, right] = args else {
                return Err(failure(
                    span,
                    format!("{name} requires two vectors or two matrices"),
                ));
            };
            match ((left).kind(), (right).kind()) {
                (ValueKind::List(left_items), ValueKind::List(right_items)) => {
                    if left_items.len() != right_items.len() {
                        return Err(failure(
                            span,
                            format!(
                                "matrix.dot requires vectors of the same length, but they hold {} and {} numbers",
                                left_items.len(),
                                right_items.len()
                            ),
                        ));
                    }
                    let mut total = 0.0;
                    for (left_item, right_item) in left_items.iter().zip(right_items.iter()) {
                        total += finite_number(span, left_item)? * finite_number(span, right_item)?;
                    }
                    Value::number(total, span)?
                }
                (ValueKind::Object(_), ValueKind::Object(_)) => {
                    let left_array = array_of(span, left)?;
                    let right_array = array_of(span, right)?;
                    if left_array.dim() != right_array.dim() {
                        let (left_rows, left_cols) = left_array.dim();
                        let (right_rows, right_cols) = right_array.dim();
                        return Err(failure(
                            span,
                            format!(
                                "matrix.dot requires matrices with matching shapes, but got {} and {}",
                                shape_text(left_rows, left_cols),
                                shape_text(right_rows, right_cols)
                            ),
                        ));
                    }
                    let mut total = 0.0;
                    for (left_item, right_item) in left_array.iter().zip(right_array.iter()) {
                        total += left_item * right_item;
                    }
                    Value::number(total, span)?
                }
                _ => {
                    return Err(failure(
                        span,
                        "matrix.dot requires two vectors or two matrices of the same kind",
                    ))
                }
            }
        }
        "matrix_norm" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a vector or matrix")));
            };
            if let ValueKind::List(items) = (value).kind() {
                let values: Result<Vec<f64>> =
                    items.iter().map(|item| finite_number(span, item)).collect();
                Value::number(vector_norm(&values?), span)?
            } else {
                let array = array_of(span, value)?;
                Value::number(array_norm(&array), span)?
            }
        }
        "matrix_rank" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            check_cubic_work(span, name, array.nrows().max(array.ncols()))?;
            Value::number(rank_of(span, &operation, &array)?, span)?
        }
        "matrix_trace" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a square matrix")));
            };
            let array = array_of(span, value)?;
            let n = require_square(span, name, &array)?;
            let mut trace = 0.0;
            for index in 0..n {
                trace += array[[index, index]];
            }
            Value::number(trace, span)?
        }
        "matrix_det" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a square matrix")));
            };
            let array = array_of(span, value)?;
            let n = require_square(span, name, &array)?;
            check_cubic_work(span, name, n)?;
            Value::number(determinant_of(span, &operation, &array)?, span)?
        }
        "matrix_inv" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a square matrix")));
            };
            let array = array_of(span, value)?;
            let n = require_square(span, name, &array)?;
            check_solve_work(span, name, n, n)?;
            let identity = Array2::<f64>::eye(n);
            let inverse = solve_system(span, &operation, &array, &identity)?;
            value_of(span, &inverse)?
        }
        "matrix_solve" => {
            let [left, right] = args else {
                return Err(failure(
                    span,
                    format!("{name} requires a square matrix and a right-hand side"),
                ));
            };
            let array = array_of(span, left)?;
            let n = require_square(span, name, &array)?;
            match (right).kind() {
                ValueKind::List(items) => {
                    if items.len() != n {
                        return Err(failure(
                            span,
                            format!(
                                "{name} requires a right-hand side with {n} rows, but the list holds {} numbers",
                                items.len()
                            ),
                        ));
                    }
                    check_solve_work(span, name, n, 1)?;
                    let values: Result<Vec<f64>> =
                        items.iter().map(|item| finite_number(span, item)).collect();
                    let rhs = Array2::from_shape_vec((n, 1), values?).map_err(|_| {
                        failure(span, "The right-hand side does not match its shape")
                    })?;
                    let solved = solve_system(span, &operation, &array, &rhs)?;
                    let mut answers = Vec::with_capacity(n);
                    for row in 0..n {
                        answers.push(Value::number(solved[[row, 0]], span)?);
                    }
                    Value::list(answers)
                }
                ValueKind::Object(_) => {
                    let rhs = array_of(span, right)?;
                    if rhs.nrows() != n {
                        let (rhs_rows, rhs_cols) = rhs.dim();
                        return Err(failure(
                            span,
                            format!(
                                "{name} requires a right-hand side with {n} rows, but got shape {}",
                                shape_text(rhs_rows, rhs_cols)
                            ),
                        ));
                    }
                    check_solve_work(span, name, n, rhs.ncols())?;
                    let solved = solve_system(span, &operation, &array, &rhs)?;
                    value_of(span, &solved)?
                }
                other => {
                    return Err(failure(
                        span,
                        format!(
                            "{name} requires a right-hand side that is a matrix or list, got {}",
                            other.type_name()
                        ),
                    ))
                }
            }
        }
        "matrix_lu" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a square matrix")));
            };
            let array = array_of(span, value)?;
            let n = require_square(span, name, &array)?;
            check_cubic_work(span, name, n)?;
            let (permutation, lower, upper) = lu_decomposition(span, &operation, &array)?;
            let p_value = value_of(span, &permutation)?;
            let l_value = value_of(span, &lower)?;
            let u_value = value_of(span, &upper)?;
            record(vec![("P", p_value), ("L", l_value), ("U", u_value)])
        }
        "matrix_qr" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            check_cubic_work(span, name, array.nrows().max(array.ncols()))?;
            let (q, r) = qr_decomposition(span, &operation, &array)?;
            let q_value = value_of(span, &q)?;
            let r_value = value_of(span, &r)?;
            record(vec![("Q", q_value), ("R", r_value)])
        }
        "matrix_cholesky" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a square matrix")));
            };
            let array = array_of(span, value)?;
            let n = require_square(span, name, &array)?;
            check_cubic_work(span, name, n)?;
            let lower = cholesky_decomposition(span, &operation, &array)?;
            value_of(span, &lower)?
        }
        "matrix_svd" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a matrix")));
            };
            let array = array_of(span, value)?;
            check_svd_work(span, name, array.nrows(), array.ncols())?;
            svd_value(span, &array)?
        }
        "matrix_eigvals" => {
            let [value] = args else {
                return Err(failure(span, format!("{name} requires a square matrix")));
            };
            let array = array_of(span, value)?;
            let factor = (JACOBI_MAX_SWEEPS.max(QR_ITERATIONS_PER_ROW) + 1) as u128;
            check_iterative_cubic_work(span, name, array.nrows(), factor)?;
            let values = eigvals_of(span, name, &array)?;
            let answers: Result<Vec<Value>> = values
                .into_iter()
                .map(|value| Value::number(value, span))
                .collect();
            Value::list(answers?)
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_kernels_match_scalar_baselines() {
        let left = [1.5, -2.0, 0.25, 4.0, 3.5, -1.0];
        let right = [2.0, 0.5, -3.0, 1.25, 0.75, -2.5];

        let mut added = left.to_vec();
        assert!(dense_binary_in_place(BinaryOp::Add, &mut added, &right));
        assert_eq!(
            added,
            vec![3.5, -1.5, -2.75, 5.25, 4.25, -3.5],
            "dense in-place add must add every element exactly"
        );

        let mut subtracted = left.to_vec();
        assert!(dense_binary_in_place(
            BinaryOp::Subtract,
            &mut subtracted,
            &right
        ));
        assert_eq!(
            subtracted,
            vec![-0.5, -2.5, 3.25, 2.75, 2.75, 1.5],
            "dense in-place subtract must subtract every element exactly"
        );

        let mut multiplied = left.to_vec();
        assert!(dense_binary_in_place(
            BinaryOp::Multiply,
            &mut multiplied,
            &right
        ));
        assert_eq!(
            multiplied,
            vec![3.0, -1.0, -0.75, 5.0, 2.625, 2.5],
            "dense in-place multiply must multiply every element exactly"
        );

        let mut divided = left.to_vec();
        assert!(dense_binary_in_place(
            BinaryOp::Divide,
            &mut divided,
            &right
        ));
        for (got, (l, r)) in divided
            .iter()
            .zip(left.iter().zip(right.iter()))
            .map(|(got, (l, r))| (*got, (*l, *r)))
        {
            let expected = l / r;
            assert!(
                (got - expected).abs() <= 1e-12 * expected.abs().max(1.0),
                "dense divide was {got}, expected {expected}"
            );
        }

        let mut scaled = left.to_vec();
        dense_scale_in_place(&mut scaled, 0.5);
        assert_eq!(
            scaled,
            vec![0.75, -1.0, 0.125, 2.0, 1.75, -0.5],
            "dense in-place scale must multiply every element exactly"
        );

        let a = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let b = [7.0, 8.0, 9.0, 10.0, 11.0, 12.0];
        assert_eq!(
            dense_dot(2, 3, 2, &a, &b),
            Some(vec![58.0, 64.0, 139.0, 154.0]),
            "a 2x3 times a 3x2 contiguous dot must match the scalar baseline"
        );
        assert!(
            dense_dot(2, 3, 2, &a, &b[..5]).is_none(),
            "a truncated right operand must be refused rather than indexed"
        );
    }

    #[test]
    fn edge_dense_kernels_propagate_nan_and_handle_empty_or_single_elements() {
        let mut nan_add = [f64::NAN];
        assert!(dense_binary_in_place(BinaryOp::Add, &mut nan_add, &[1.0]));
        assert!(nan_add[0].is_nan());
        let mut nan_scale = [f64::NAN];
        dense_scale_in_place(&mut nan_scale, 2.0);
        assert!(nan_scale[0].is_nan());
        let mut single_scale = [2.0];
        dense_scale_in_place(&mut single_scale, 3.0);
        assert_eq!(single_scale, [6.0]);
        assert!(dense_dot(1, 1, 1, &[f64::NAN], &[2.0]).expect("matching 1x1 shapes")[0].is_nan());
        assert_eq!(
            dense_dot(1, 1, 1, &[2.0], &[3.0]),
            Some(vec![6.0]),
            "a one-element dot is one product"
        );

        let mut empty: [f64; 0] = [];
        assert!(dense_binary_in_place(BinaryOp::Add, &mut empty, &[]));
        let mut empty_scale: [f64; 0] = [];
        dense_scale_in_place(&mut empty_scale, 5.0);
        assert!(empty_scale.is_empty());
        let mut four = [1.0, 2.0, 3.0, 4.0];
        assert!(dense_binary_in_place(
            BinaryOp::Add,
            &mut four,
            &[5.0, 6.0, 7.0, 8.0]
        ));
        assert_eq!(
            four,
            [6.0, 8.0, 10.0, 12.0],
            "a length that is an exact multiple of four must take only the wide path"
        );
        let mut five = [1.0, 2.0, 3.0, 4.0, 5.0];
        dense_scale_in_place(&mut five, 2.0);
        assert_eq!(
            five,
            [2.0, 4.0, 6.0, 8.0, 10.0],
            "a remainder after the four-wide chunks must still be scaled"
        );
        assert_eq!(dense_dot(0, 0, 0, &[], &[]), Some(Vec::<f64>::new()));
        assert_eq!(
            dense_dot(2, 0, 3, &[], &[]),
            Some(vec![0.0; 6]),
            "a 2x0 times a 0x3 product is six zeros"
        );

        let mut mismatched = [1.0];
        assert!(
            !dense_binary_in_place(BinaryOp::Add, &mut mismatched, &[1.0, 2.0]),
            "a mismatched dense right operand must be refused"
        );
        let mut truncated_left = [1.0];
        assert!(
            !dense_binary_in_place(BinaryOp::Add, &mut truncated_left, &[]),
            "a truncated left operand must be refused"
        );

        let a = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let b = [7.0, 8.0, 9.0, 10.0, 11.0, 12.0];
        let oversized: [f64; 8] = [0.0; 8];
        assert!(
            dense_dot(2, 3, 2, &a[..5], &b).is_none(),
            "a truncated left operand must be refused rather than indexed"
        );
        assert!(
            dense_dot(2, 3, 2, &oversized, &b).is_none(),
            "an oversized left operand must be refused rather than indexed"
        );
        assert!(
            dense_dot(usize::MAX, 2, 3, &[], &[]).is_none(),
            "left dimension overflow must return None rather than wrap or panic"
        );
        assert!(
            dense_dot(2, usize::MAX, 3, &[], &[]).is_none(),
            "inner dimension overflow must return None rather than wrap or panic"
        );
        assert!(dense_dot_eligible(4, 4, 4));
        assert!(dense_dot_eligible(2, 3, 10));
        assert!(!dense_dot_eligible(2, 3, 11));
        assert!(!dense_dot_eligible(8, 8, 8));
        assert!(!dense_dot_eligible(usize::MAX, usize::MAX, usize::MAX));
    }

    #[test]
    fn edge_contiguous_kernels_refuse_non_contiguous_layouts() {
        let standard =
            Array2::from_shape_vec((2, 3), vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).expect("shape");
        let mut reversed = standard.clone().reversed_axes();
        assert!(
            !reversed.is_standard_layout(),
            "the fixture must be a genuinely non-contiguous owned matrix"
        );
        let right = Array2::from_shape_vec((3, 2), vec![1.0; 6]).expect("shape");
        assert!(
            !contiguous_binary_in_place(&mut reversed, &right, BinaryOp::Add),
            "a non-contiguous left matrix must be refused"
        );
        assert!(
            !contiguous_scale_in_place(&mut reversed, 2.0),
            "a non-contiguous scaled matrix must be refused"
        );
        let error = contiguous_dot(
            Span::unknown(),
            &reversed,
            &Array2::from_shape_vec((2, 3), vec![1.0; 6]).expect("shape"),
        )
        .expect_err("a non-contiguous dot must be refused cleanly");
        assert!(
            matches!(error, Error::Runtime(ref message, _) if message.contains("contiguous")),
            "the refusal must be a catchable runtime error naming contiguity, got {error:?}"
        );

        let ones = builtin(
            Span::unknown(),
            "matrix_ones",
            &[Value::Number(2.0), Value::Number(2.0)],
        )
        .expect("ones runs")
        .expect("matrix_ones is a matrix builtin");
        let mut left = array_of(Span::unknown(), &ones).expect("decoded matrix");
        let right = array_of(Span::unknown(), &ones).expect("decoded matrix");
        assert!(
            contiguous_binary_in_place(&mut left, &right, BinaryOp::Add),
            "decoded contiguous matrices must take the contiguous kernel"
        );
        assert_eq!(left, Array2::from_elem((2, 2), 2.0));
        assert!(
            contiguous_scale_in_place(&mut left, 3.0),
            "a decoded contiguous matrix must take the contiguous scale kernel"
        );
        assert_eq!(left, Array2::from_elem((2, 2), 6.0));
        let mismatched = Array2::from_shape_vec((1, 2), vec![1.0, 2.0]).expect("standard layout");
        assert!(
            !contiguous_binary_in_place(&mut left, &mismatched, BinaryOp::Add),
            "a shape mismatch must be refused before the kernel runs"
        );

        let added = builtin(Span::unknown(), "matrix_add", &[ones.clone(), ones.clone()])
            .expect("add runs")
            .expect("matrix_add is a matrix builtin");
        assert_eq!(
            array_of(Span::unknown(), &added).expect("decoded result"),
            Array2::from_elem((2, 2), 2.0)
        );
        let scaled = builtin(Span::unknown(), "matrix_scale", &[ones, Value::Number(2.0)])
            .expect("scale runs")
            .expect("matrix_scale is a matrix builtin");
        assert_eq!(
            array_of(Span::unknown(), &scaled).expect("decoded result"),
            Array2::from_elem((2, 2), 2.0)
        );
    }

    #[test]
    fn edge_matrix_builtin_rejects_nan_elements_cleanly() {
        let mut fields = Fields::new();
        fields.insert(ROWS_FIELD.to_string(), Value::Number(1.0));
        fields.insert(COLS_FIELD.to_string(), Value::Number(1.0));
        fields.insert(
            DATA_FIELD.to_string(),
            Value::list(vec![Value::Number(f64::NAN)]),
        );
        let with_nan = Value::object(OBJECT_NAME.to_string(), fields);
        let error = builtin(
            Span::unknown(),
            "matrix_scale",
            &[with_nan.clone(), Value::Number(2.0)],
        )
        .expect_err("a NaN matrix element must be refused");
        let message = match error {
            Error::Runtime(message, _) => message,
            other => panic!("the refusal must be a catchable runtime error, got {other:?}"),
        };
        assert!(
            message.contains("finite numbers"),
            "the refusal must name the non-finite value, got {message}"
        );

        let ones = builtin(
            Span::unknown(),
            "matrix_ones",
            &[Value::Number(1.0), Value::Number(1.0)],
        )
        .expect("ones runs")
        .expect("matrix_ones is a matrix builtin");
        let error = builtin(Span::unknown(), "matrix_add", &[with_nan, ones])
            .expect_err("a NaN matrix element must be refused by add too");
        assert!(
            matches!(error, Error::Runtime(ref message, _) if message.contains("finite numbers")),
            "the refusal must be a catchable runtime error naming finite numbers, got {error:?}"
        );
    }

    #[test]
    fn edge_matmul_work_limit_allows_the_exact_threshold() {
        let left = Array2::<f64>::zeros((500, 1000));
        let right = Array2::<f64>::zeros((1000, 1000));
        assert_eq!(
            500u128 * 1000 * 1000,
            MAX_MULTIPLY_ADDS,
            "the fixture must sit exactly on the threshold"
        );
        assert!(
            check_matmul_work(Span::unknown(), &left, &right).is_ok(),
            "a product at exactly the limit must be allowed"
        );
    }

    #[test]
    fn edge_matmul_work_limit_refuses_one_step_over() {
        let left = Array2::<f64>::zeros((501, 1000));
        let right = Array2::<f64>::zeros((1000, 1000));
        let error = check_matmul_work(Span::unknown(), &left, &right)
            .expect_err("a product one multiply-add over the limit must be refused");
        let Error::Runtime(message, _) = error else {
            panic!("the refusal must be a catchable runtime error, got {error:?}");
        };
        assert!(
            message.contains("multiply-adds") && message.contains("limit of 500000000"),
            "the refusal must name the work and the limit, got {message}"
        );
    }

    #[test]
    fn edge_jacobi_refuses_when_sweeps_are_exhausted() {
        let a =
            Array2::from_shape_vec((2, 2), vec![1.0, 1.0, 1.0, 1.0]).expect("2x2 shape matches");
        let error = jacobi_eigen_with_sweeps(Span::unknown(), "matrix.eigvals", &a, 0)
            .expect_err("an unconverged Jacobi eigendecomposition must be refused");
        let Error::Runtime(message, _) = error else {
            panic!("the refusal must be a catchable runtime error, got {error:?}");
        };
        assert!(
            message.contains("did not converge"),
            "the refusal must say it did not converge, got {message}"
        );
    }

    #[test]
    fn edge_qr_eigvals_refuse_when_iterations_are_exhausted() {
        let a = Array2::from_shape_vec((3, 3), vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 10.0])
            .expect("3x3 shape matches");
        let error = eigvals_of_with_iteration_limit(Span::unknown(), "matrix.eigvals", &a, 0)
            .expect_err("an unconverged QR eigvals run must be refused");
        let Error::Runtime(message, _) = error else {
            panic!("the refusal must be a catchable runtime error, got {error:?}");
        };
        assert!(
            message.contains("did not converge"),
            "the refusal must say it did not converge, got {message}"
        );
    }

    #[test]
    fn edge_max_abs_propagates_nan_and_entry_points_refuse_it() {
        let nan_matrix = Array2::from_shape_vec((2, 2), vec![f64::NAN, 0.0, 0.0, 0.0])
            .expect("2x2 shape matches");
        assert!(
            max_abs_of(&nan_matrix).is_nan(),
            "a NaN entry must not be hidden by the maximum fold"
        );
        assert!(determinant_of(Span::unknown(), "matrix.det", &nan_matrix).is_err());
        assert!(rank_of(Span::unknown(), "matrix.rank", &nan_matrix).is_err());
        assert!(cholesky_decomposition(Span::unknown(), "matrix.cholesky", &nan_matrix).is_err());
        assert!(svd_value(Span::unknown(), &nan_matrix).is_err());
        assert!(eigvals_of(Span::unknown(), "matrix.eigvals", &nan_matrix).is_err());
        let sparse_nan = Array2::from_shape_vec((2, 2), vec![0.0, f64::NAN, 0.0, 0.0])
            .expect("2x2 shape matches");
        assert!(
            eigvals_of(Span::unknown(), "matrix.eigvals", &sparse_nan).is_err(),
            "an off-diagonal NaN must not be mistaken for a symmetric zero matrix"
        );
    }

    #[test]
    fn edge_svd_work_budget_counts_the_long_dimension_in_the_jacobi_term() {
        let tall = check_svd_work(Span::unknown(), "matrix.svd", 100_000, 10)
            .expect_err("a 100000 by 10 Jacobi SVD exceeds the multiply-add budget");
        let Error::Runtime(message, _) = tall else {
            panic!("the refusal must be a catchable runtime error, got {tall:?}");
        };
        assert!(
            message.contains("500000000"),
            "the refusal must name the multiply-add limit, got {message}"
        );
        assert!(
            check_svd_work(Span::unknown(), "matrix.svd", 2, 257).is_ok(),
            "a 2 by 257 SVD transposes to a 257 by 2 working matrix and fits"
        );
        assert!(
            check_svd_work(Span::unknown(), "matrix.svd", 257, 2).is_ok(),
            "a 257 by 2 SVD only has two short-side columns"
        );
        assert!(
            check_svd_work(Span::unknown(), "matrix.svd", 257, 257).is_err(),
            "a 257 by 257 SVD needs more than the multiply-add budget"
        );
    }

    #[test]
    fn edge_solve_work_budget_counts_the_right_hand_side_columns() {
        assert!(
            check_solve_work(Span::unknown(), "matrix.inv", 790, 790).is_err(),
            "a 790 by 790 inverse performs two cubic terms and must be refused"
        );
        assert!(
            check_solve_work(Span::unknown(), "matrix.solve", 700, 1428).is_err(),
            "a 700 by 1428 right-hand side must count toward the solve budget"
        );
        assert!(
            check_solve_work(Span::unknown(), "matrix.solve", 700, 1).is_ok(),
            "a 700 by 700 solve with one right-hand side is under the limit"
        );
    }
}
