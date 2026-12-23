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
            if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 && *n <= usize::MAX as f64 =>
        {
            Ok(*n as usize)
        }
        ValueKind::Number(n) => Err(failure(
            span,
            format!(
                "{what} must be a whole number of at least 0, got {}",
                Value::Number(*n)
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
        ValueKind::Number(n) if n.is_finite() => Ok(*n),
        ValueKind::Number(n) => Err(failure(
            span,
            format!(
                "Matrix values must be finite numbers, got {}",
                Value::Number(*n)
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

pub fn text(name: &str, fields: &Fields) -> Option<String> {
    if !is_matrix(name, fields) {
        return None;
    }
    let rows = match (fields.get(ROWS_FIELD)).kind() {
        Some(ValueKind::Number(n)) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 => *n as usize,
        _ => return None,
    };
    let cols = match (fields.get(COLS_FIELD)).kind() {
        Some(ValueKind::Number(n)) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 => *n as usize,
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
                Value::Number(*n),
                len,
                what,
                if len == 1 { "" } else { "s" }
            ),
        ));
    }
    let offset = if *n < 0.0 { None } else { Some(*n as i64) }
        .and_then(|offset| usize::try_from(offset).ok());
    match offset {
        Some(offset) if offset < len => Ok(offset),
        _ => Err(failure(
            span,
            format!(
                "Index {} is out of bounds: the matrix has {} {}{}",
                Value::Number(*n),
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
}
