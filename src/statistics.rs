//! Descriptive statistics over a list of numbers.
//!
//! These live on the shared builtin path, `crate::runtime::builtin`, so the
//! tree-walker and the bytecode VM answer from one implementation. The exact
//! definitions are in SPEC.md § math: variance and standard deviation are the
//! population forms, an even median is the mean of the two middle values, a
//! percentile linearly interpolates between `(n-1) * p / 100` and the next
//! rank, and mode answers every tied value in ascending order.

use crate::error::{Error, Result, Span};
use crate::value::{finite_number, Fields, Value, ValueKind, ValueKindOption};

/// Answers the statistics builtins, or `None` when `name` is not one of them.
pub fn builtin(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    let answer = match name {
        "mean" => {
            let numbers = one_list(span, name, args)?;
            non_empty(span, name, &numbers)?;
            Value::number(mean_of(&numbers), span)?
        }
        "median" => {
            let mut numbers = one_list(span, name, args)?;
            Value::number(median_of(span, name, &mut numbers)?, span)?
        }
        "mode" => {
            let numbers = one_list(span, name, args)?;
            Value::list(
                modes_of(span, name, &numbers)?
                    .into_iter()
                    .map(Value::Number)
                    .collect(),
            )
        }
        "variance" => {
            let numbers = one_list(span, name, args)?;
            Value::number(variance_of(span, name, &numbers)?, span)?
        }
        "standard_deviation" => {
            let numbers = one_list(span, name, args)?;
            Value::number(variance_of(span, name, &numbers)?.sqrt(), span)?
        }
        "percentile" => {
            let numbers = one_list(span, name, args)?;
            let rank = match (args.get(1)).kind() {
                Some(ValueKind::Number(rank)) => rank,
                Some(other) => {
                    return Err(Error::Runtime(
                        format!(
                            "percentile needs a number from 0 to 100, but was given {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
                None => {
                    return Err(Error::Runtime(
                        "percentile needs a list of numbers and a rank from 0 to 100".to_string(),
                        span,
                    ))
                }
            };
            Value::number(percentile_of(span, &numbers, rank)?, span)?
        }
        "correlation" => {
            let (left, right) = two_lists(span, name, args)?;
            Value::number(correlation_of(span, &left, &right)?, span)?
        }
        "covariance" => {
            let (left, right) = two_lists(span, name, args)?;
            Value::number(covariance_of(span, &left, &right)?, span)?
        }
        "spearman" => {
            let (left, right) = two_lists(span, name, args)?;
            Value::number(spearman_of(span, &left, &right)?, span)?
        }
        "z_scores" => {
            let numbers = one_list(span, name, args)?;
            let scores = z_scores_of(span, name, &numbers)?;
            Value::list(
                scores
                    .into_iter()
                    .map(|score| Value::number(score, span))
                    .collect::<Result<Vec<_>>>()?,
            )
        }
        "linear_regression" => {
            let (x, y) = two_lists(span, name, args)?;
            regression_value(span, &x, &y)?
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

/// A numerically stable online mean and sum of squared deviations.
///
/// This is Welford's recurrence. The mean update uses `mean + delta / n`
/// whenever that stays finite, which keeps subnormals and repeated large
/// values exact. When the difference of two finite values overflows (for
/// example `MAX - (-MAX)`), the scaled ratio form
/// `mean * (n - 1) / n + value / n` updates the mean without creating an
/// infinity. The sum of squared deviations can still overflow when the true
/// variance itself is larger than `f64::MAX`; the list helpers scale the input
/// by a power of two first when values are extreme, so finite variances remain
/// finite and non-finite answers are refused rather than stored.
#[derive(Debug, Clone)]
pub struct Welford {
    count: usize,
    mean: f64,
    m2: f64,
}

impl Welford {
    /// An empty accumulator with mean zero.
    pub fn new() -> Self {
        Self {
            count: 0,
            mean: 0.0,
            m2: 0.0,
        }
    }

    /// Accumulates every value in order.
    pub fn from_slice(values: &[f64]) -> Self {
        let mut accumulator = Self::new();
        for &value in values {
            accumulator.push(value);
        }
        accumulator
    }

    /// Adds one observation to the stream.
    pub fn push(&mut self, value: f64) {
        self.count += 1;
        if self.count == 1 {
            self.mean = value;
            self.m2 = 0.0;
            return;
        }
        let n = self.count as f64;
        let previous_mean = self.mean;
        let delta = value - previous_mean;
        let candidate = previous_mean + delta / n;
        self.mean = if delta.is_finite() && candidate.is_finite() {
            candidate
        } else {
            // Ratio form: each term is at most the original finite magnitude,
            // so it cannot overflow merely because the two values are far apart.
            (previous_mean / n) * (n - 1.0) + value / n
        };
        let second_delta = value - self.mean;
        let increment = delta * second_delta;
        if self.m2.is_finite() && increment.is_finite() {
            let updated = self.m2 + increment;
            self.m2 = if updated.is_finite() {
                updated
            } else {
                f64::INFINITY
            };
        } else {
            self.m2 = f64::INFINITY;
        }
    }

    /// Merges another accumulator's stream into this one using Chan's
    /// parallel update, so separately accumulated halves combine without a
    /// rescan. This is a public Rust-library combinator, not a Redblue
    /// builtin: no language-level value constructs a streaming accumulator.
    /// When the group means are so far apart that their difference overflows,
    /// the mean falls back to a weighted ratio form. The between-group term is
    /// computed from the raw means, so a combined sum of squared deviations
    /// beyond `f64::MAX` saturates to infinity; builtin callers such as
    /// `variance` pre-scale extreme inputs by a power of two so a finite
    /// variance remains finite.
    pub fn merge(&mut self, other: &Self) {
        if other.count == 0 {
            return;
        }
        if self.count == 0 {
            *self = other.clone();
            return;
        }
        let n1 = self.count as f64;
        let n2 = other.count as f64;
        let total = n1 + n2;
        let delta = other.mean - self.mean;
        let candidate = self.mean + delta * (n2 / total);
        self.mean = if delta.is_finite() && candidate.is_finite() {
            candidate
        } else {
            self.mean * (n1 / total) + other.mean * (n2 / total)
        };
        let correction = if delta.is_finite() {
            let weight = (n1 / total) * n2;
            let increment = delta * delta * weight;
            if increment.is_finite() {
                increment
            } else {
                f64::INFINITY
            }
        } else {
            f64::INFINITY
        };
        let combined = self.m2 + other.m2 + correction;
        self.m2 = if self.m2.is_nan() || other.m2.is_nan() || correction.is_nan() {
            f64::NAN
        } else if combined.is_finite() {
            combined
        } else {
            f64::INFINITY
        };
        self.count += other.count;
    }

    /// The number of observations pushed so far.
    pub fn count(&self) -> usize {
        self.count
    }

    /// The running arithmetic mean.
    pub fn mean(&self) -> f64 {
        self.mean
    }

    /// The sum of squared deviations from the running mean.
    pub fn m2(&self) -> f64 {
        self.m2
    }

    /// The population variance of the observed stream.
    pub fn variance(&self) -> f64 {
        if self.count == 0 {
            f64::NAN
        } else {
            self.m2 / self.count as f64
        }
    }
}

impl Default for Welford {
    fn default() -> Self {
        Self::new()
    }
}

/// Online means, sums of squares and cross-products for two paired streams.
#[derive(Debug, Clone)]
struct OnlineBivariate {
    count: usize,
    mean_x: f64,
    mean_y: f64,
    m2_x: f64,
    m2_y: f64,
    co_moment: f64,
}

impl OnlineBivariate {
    fn new() -> Self {
        Self {
            count: 0,
            mean_x: 0.0,
            mean_y: 0.0,
            m2_x: 0.0,
            m2_y: 0.0,
            co_moment: 0.0,
        }
    }

    fn push(&mut self, x: f64, y: f64) {
        self.count += 1;
        if self.count == 1 {
            self.mean_x = x;
            self.mean_y = y;
            self.m2_x = 0.0;
            self.m2_y = 0.0;
            self.co_moment = 0.0;
            return;
        }
        let n = self.count as f64;
        let old_mean_x = self.mean_x;
        let old_mean_y = self.mean_y;
        let delta_x = x - old_mean_x;
        let delta_y = y - old_mean_y;
        let candidate_x = old_mean_x + delta_x / n;
        let candidate_y = old_mean_y + delta_y / n;
        self.mean_x = if delta_x.is_finite() && candidate_x.is_finite() {
            candidate_x
        } else {
            (old_mean_x / n) * (n - 1.0) + x / n
        };
        self.mean_y = if delta_y.is_finite() && candidate_y.is_finite() {
            candidate_y
        } else {
            (old_mean_y / n) * (n - 1.0) + y / n
        };
        let second_delta_x = x - self.mean_x;
        let second_delta_y = y - self.mean_y;
        let increment_x = delta_x * second_delta_x;
        let increment_y = delta_y * second_delta_y;
        let increment_co = delta_x * second_delta_y;
        if self.m2_x.is_finite() && increment_x.is_finite() {
            self.m2_x += increment_x;
        } else {
            self.m2_x = f64::INFINITY;
        }
        if self.m2_y.is_finite() && increment_y.is_finite() {
            self.m2_y += increment_y;
        } else {
            self.m2_y = f64::INFINITY;
        }
        if self.co_moment.is_finite() && increment_co.is_finite() {
            self.co_moment += increment_co;
        } else {
            self.co_moment = f64::INFINITY;
        }
    }

    fn covariance(&self) -> f64 {
        if self.count == 0 {
            f64::NAN
        } else {
            self.co_moment / self.count as f64
        }
    }

    fn variance_x(&self) -> f64 {
        if self.count == 0 {
            f64::NAN
        } else {
            self.m2_x / self.count as f64
        }
    }

    fn variance_y(&self) -> f64 {
        if self.count == 0 {
            f64::NAN
        } else {
            self.m2_y / self.count as f64
        }
    }
}

fn one_list(span: Span, name: &str, args: &[Value]) -> Result<Vec<f64>> {
    match (args.first()).kind() {
        Some(ValueKind::List(items)) => numbers_from(span, name, &items),
        Some(other) => Err(Error::Runtime(
            format!(
                "{name} requires a list of numbers, but was given {}",
                other.type_name()
            ),
            span,
        )),
        None => Err(Error::Runtime(
            format!("{name} requires a list of numbers"),
            span,
        )),
    }
}

fn two_lists(span: Span, name: &str, args: &[Value]) -> Result<(Vec<f64>, Vec<f64>)> {
    let left = one_list(span, name, args)?;
    let right = match (args.get(1)).kind() {
        Some(ValueKind::List(items)) => numbers_from(span, name, &items)?,
        Some(other) => {
            return Err(Error::Runtime(
                format!(
                    "{name} requires two lists of numbers, but the second is {}",
                    other.type_name()
                ),
                span,
            ))
        }
        None => {
            return Err(Error::Runtime(
                format!("{name} requires two lists of numbers"),
                span,
            ))
        }
    };
    Ok((left, right))
}

fn numbers_from(span: Span, name: &str, items: &[Value]) -> Result<Vec<f64>> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match (item).kind() {
            ValueKind::Number(number) => finite_number(number, span),
            other => Err(Error::Runtime(
                format!(
                    "{name} requires a list of numbers, but item {index} is {}",
                    other.type_name()
                ),
                span,
            )),
        })
        .collect()
}

fn non_empty<'a>(span: Span, name: &str, numbers: &'a [f64]) -> Result<&'a [f64]> {
    if numbers.is_empty() {
        Err(Error::Runtime(
            format!("{name} requires a list with at least one number, but the list is empty"),
            span,
        ))
    } else {
        Ok(numbers)
    }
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

fn scaled_compensated_sum(numbers: &[f64], scale: f64) -> f64 {
    compensated_sum(numbers.iter().map(|number| number / scale))
        .unwrap_or_else(|| numbers.iter().map(|number| number / scale).sum())
}

fn mean_of(numbers: &[f64]) -> f64 {
    let count = numbers.len() as f64;
    if let Some(sum) = compensated_sum(numbers.iter().copied()) {
        let mean = sum / count;
        if mean.is_finite() {
            return mean;
        }
    }
    let scale = overflow_scale(numbers.len());
    let scaled = scaled_compensated_sum(numbers, scale);
    let restored = scaled * scale;
    let mean = if restored.is_finite() {
        restored / count
    } else {
        (scaled / count) * scale
    };
    if mean.is_finite() {
        mean
    } else {
        Welford::from_slice(numbers).mean()
    }
}

fn sorted(numbers: &[f64]) -> Vec<f64> {
    let mut sorted = numbers.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted
}

fn median_of(span: Span, name: &str, numbers: &mut [f64]) -> Result<f64> {
    non_empty(span, name, numbers)?;
    numbers.sort_by(f64::total_cmp);
    let middle = numbers.len() / 2;
    Ok(if numbers.len().is_multiple_of(2) {
        // Subnormals first: averaging them as two halves underflows to zero.
        interpolate(numbers[middle - 1], numbers[middle], 0.5)
    } else {
        numbers[middle]
    })
}

/// The point `weight` of the way from `low` to `high`.
///
/// `low * (1 - weight) + high * weight` rounds each product on its own, so
/// two subnormal inputs both round to zero: the midpoint of `[5e-324, 5e-324]`
/// came back as `0`. Subtracting first keeps that case exact, and fusing the
/// scale into the addition (`(high - low).mul_add(weight, low)`) keeps the
/// span from underflowing before it meets `low`: the midpoint of two adjacent
/// subnormals is 1.5 ULPs, which ties to even and answers the upper neighbour
/// rather than `low`. A pair that straddles zero can overflow that difference
/// (`[-MAX, MAX]`), so only an infinite span falls back to a fused scaled sum.
/// A finite opposite-sign span still uses the exact difference, which also
/// makes the exact midpoint of `[-5e-324, 5e-324]` positive zero instead of
/// the `-0.0` a rounded negative product would produce.
fn interpolate(low: f64, high: f64, weight: f64) -> f64 {
    if weight == 0.0 {
        return low;
    }
    if weight == 1.0 {
        return high;
    }
    let span = high - low;
    if span.is_finite() {
        span.mul_add(weight, low)
    } else {
        low.mul_add(1.0 - weight, high * weight)
    }
}

fn modes_of(span: Span, name: &str, numbers: &[f64]) -> Result<Vec<f64>> {
    non_empty(span, name, numbers)?;
    // `-0.0` and `0.0` are equal to a program (`is`), so they are one value
    // here rather than two modes with one occurrence each.
    let mut sorted: Vec<f64> = numbers
        .iter()
        .map(|number| if *number == 0.0 { 0.0 } else { *number })
        .collect();
    sorted.sort_by(f64::total_cmp);

    let mut runs: Vec<(f64, usize)> = Vec::new();
    for number in sorted {
        match runs.last_mut() {
            Some((value, count)) if *value == number => *count += 1,
            _ => runs.push((number, 1)),
        }
    }
    let highest = runs.iter().map(|(_, count)| *count).max().unwrap_or(0);
    let mut modes: Vec<f64> = runs
        .into_iter()
        .filter(|(_, count)| *count == highest)
        .map(|(value, _)| value)
        .collect();
    modes.sort_by(f64::total_cmp);
    Ok(modes)
}

/// A power of two that brings the largest magnitude near one.
///
/// Dividing by a power of two is exact in binary floating point, so this adds
/// no rounding error while keeping Welford's products inside the finite range.
/// Rescaling in both directions also keeps tiny magnitudes from underflowing
/// their squared deviations to zero, where a varying list would otherwise look
/// constant; the scale cancels from every scale-invariant answer.
fn overflow_safe_scale(max_abs: f64) -> f64 {
    if !max_abs.is_finite() || max_abs == 0.0 {
        return 1.0;
    }
    let exponent = (max_abs.log2().ceil() as i32).clamp(-1022, 1023);
    2f64.powi(exponent)
}

fn max_abs_of(numbers: &[f64]) -> f64 {
    numbers
        .iter()
        .fold(0.0f64, |scale, value| scale.max(value.abs()))
}

/// Multiplies `value` by `2^exponent` without forming an overflowing
/// intermediate power of two, so a finite result is restored intact.
fn scale_by_power_of_two(value: f64, exponent: i32) -> f64 {
    if value == 0.0 || !value.is_finite() {
        return value;
    }
    let mut result = value;
    let mut remaining = exponent;
    while remaining > 0 {
        let step = remaining.min(1023);
        result *= 2f64.powi(step);
        if !result.is_finite() {
            return result;
        }
        remaining -= step;
    }
    while remaining < 0 {
        let step = (-remaining).min(1022);
        result *= 2f64.powi(-step);
        if result == 0.0 {
            return result;
        }
        remaining += step;
    }
    result
}

fn variance_of(span: Span, name: &str, numbers: &[f64]) -> Result<f64> {
    non_empty(span, name, numbers)?;
    let scale = overflow_safe_scale(max_abs_of(numbers));
    let scaled: Vec<f64> = numbers.iter().map(|number| number / scale).collect();
    let accumulator = Welford::from_slice(&scaled);
    let variance = accumulator.variance();
    if scale == 1.0 {
        Ok(variance)
    } else if variance.is_finite() {
        // Multiply in two steps so a finite variance near the top of the range
        // never goes through an infinite `scale * scale` intermediate.
        Ok((variance * scale) * scale)
    } else {
        Ok(variance)
    }
}

fn covariance_of(span: Span, left: &[f64], right: &[f64]) -> Result<f64> {
    if left.len() != right.len() {
        return Err(Error::Runtime(
            format!(
                "covariance requires two lists of the same length, but they hold {} and {} numbers",
                left.len(),
                right.len()
            ),
            span,
        ));
    }
    if left.len() < 2 {
        return Err(Error::Runtime(
            "covariance requires at least two pairs of numbers".to_string(),
            span,
        ));
    }
    let scale_x = overflow_safe_scale(max_abs_of(left));
    let scale_y = overflow_safe_scale(max_abs_of(right));
    let mut accumulator = OnlineBivariate::new();
    for (x, y) in left.iter().zip(right) {
        accumulator.push(x / scale_x, y / scale_y);
    }
    let scaled = accumulator.covariance();
    Ok((scaled * scale_x) * scale_y)
}

/// Ranks from smallest to largest, giving tied values their average rank.
fn ranks_of(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]).then(a.cmp(&b)));
    let mut ranks = vec![0.0; values.len()];
    let mut start = 0;
    while start < order.len() {
        let mut end = start + 1;
        while end < order.len() && values[order[end]] == values[order[start]] {
            end += 1;
        }
        // One-based ranks `start + 1` through `end`.
        let average = ((start + 1) as f64 + end as f64) / 2.0;
        for &index in &order[start..end] {
            ranks[index] = average;
        }
        start = end;
    }
    ranks
}

fn spearman_of(span: Span, left: &[f64], right: &[f64]) -> Result<f64> {
    if left.len() != right.len() {
        return Err(Error::Runtime(
            format!(
                "spearman requires two lists of the same length, but they hold {} and {} numbers",
                left.len(),
                right.len()
            ),
            span,
        ));
    }
    if left.len() < 2 {
        return Err(Error::Runtime(
            "spearman requires at least two pairs of numbers".to_string(),
            span,
        ));
    }
    let left_ranks = ranks_of(left);
    let right_ranks = ranks_of(right);
    let left_flat = left_ranks.iter().all(|rank| *rank == left_ranks[0]);
    let right_flat = right_ranks.iter().all(|rank| *rank == right_ranks[0]);
    if left_flat || right_flat {
        return Err(Error::Runtime(
            "spearman has no answer when either list never varies".to_string(),
            span,
        ));
    }
    correlation_of(span, &left_ranks, &right_ranks)
}

fn z_scores_of(span: Span, name: &str, numbers: &[f64]) -> Result<Vec<f64>> {
    non_empty(span, name, numbers)?;
    // Scale every value by one power of two before computing the mean and the
    // deviation, so a stream near the top of the range neither overflows its
    // deviations nor squares a huge mean difference. The scale cancels in the
    // z-score ratio, so the answers are unchanged.
    let scale = overflow_safe_scale(max_abs_of(numbers));
    let scaled: Vec<f64> = numbers.iter().map(|number| number / scale).collect();
    let accumulator = Welford::from_slice(&scaled);
    let variance = accumulator.variance();
    if !variance.is_finite() {
        return Err(Error::Runtime(
            format!("{name} variance is too large to hold as a finite number"),
            span,
        ));
    }
    if variance == 0.0 {
        return Err(Error::Runtime(
            format!("{name} has no answer when the list never varies"),
            span,
        ));
    }
    let deviation = variance.sqrt();
    let mean = accumulator.mean();
    scaled
        .iter()
        .map(|number| {
            let score = (number - mean) / deviation;
            if score.is_finite() {
                Ok(score)
            } else {
                Err(Error::Runtime(
                    format!("{name} produced a score that is not a finite number"),
                    span,
                ))
            }
        })
        .collect()
}

fn regression_value(span: Span, x: &[f64], y: &[f64]) -> Result<Value> {
    if x.len() != y.len() {
        return Err(Error::Runtime(
            format!(
                "linear_regression requires two lists of the same length, but they hold {} and {} numbers",
                x.len(),
                y.len()
            ),
            span,
        ));
    }
    if x.len() < 2 {
        return Err(Error::Runtime(
            "linear_regression requires at least two pairs of numbers".to_string(),
            span,
        ));
    }
    let scale_x = overflow_safe_scale(max_abs_of(x));
    let scale_y = overflow_safe_scale(max_abs_of(y));
    let mut accumulator = OnlineBivariate::new();
    for (left, right) in x.iter().zip(y) {
        accumulator.push(left / scale_x, right / scale_y);
    }
    let variance_x = accumulator.variance_x();
    let variance_y = accumulator.variance_y();
    let covariance = accumulator.covariance();
    if !variance_x.is_finite() || variance_x == 0.0 {
        return Err(Error::Runtime(
            "linear_regression has no answer when x never varies".to_string(),
            span,
        ));
    }
    if !variance_y.is_finite() || variance_y == 0.0 {
        return Err(Error::Runtime(
            "linear_regression has no answer when y never varies".to_string(),
            span,
        ));
    }
    if !covariance.is_finite() {
        return Err(Error::Runtime(
            "linear_regression covariance is too large to hold as a finite number".to_string(),
            span,
        ));
    }
    let scale_exponent = scale_y.log2() as i32 - scale_x.log2() as i32;
    let slope = scale_by_power_of_two(covariance / variance_x, scale_exponent);
    let mean_x = accumulator.mean_x * scale_x;
    let mean_y = accumulator.mean_y * scale_y;
    let intercept = mean_y - slope * mean_x;
    let denominator = (variance_x * variance_y).sqrt();
    let correlation = if denominator == 0.0 || !denominator.is_finite() {
        return Err(Error::Runtime(
            "linear_regression correlation is not a finite number".to_string(),
            span,
        ));
    } else {
        (covariance / denominator).clamp(-1.0, 1.0)
    };
    let r_squared = (correlation * correlation).clamp(0.0, 1.0);
    let slope = Value::number(slope, span)?;
    let intercept = Value::number(intercept, span)?;
    let r_squared = Value::number(r_squared, span)?;
    let correlation = Value::number(correlation, span)?;
    let mut fields = Fields::new();
    fields.insert("slope".to_string(), slope);
    fields.insert("intercept".to_string(), intercept);
    fields.insert("r_squared".to_string(), r_squared.clone());
    fields.insert("r2".to_string(), r_squared);
    fields.insert("correlation".to_string(), correlation);
    Ok(Value::record(fields))
}

fn percentile_of(span: Span, numbers: &[f64], rank: f64) -> Result<f64> {
    if !rank.is_finite() || !(0.0..=100.0).contains(&rank) {
        return Err(Error::Runtime(
            format!("percentile needs a rank from 0 to 100, but was given {rank}"),
            span,
        ));
    }
    non_empty(span, "percentile", numbers)?;
    let sorted = sorted(numbers);
    let position = (sorted.len() - 1) as f64 * rank / 100.0;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    let weight = position - lower as f64;
    Ok(interpolate(sorted[lower], sorted[upper], weight))
}

fn correlation_of(span: Span, left: &[f64], right: &[f64]) -> Result<f64> {
    if left.len() != right.len() {
        return Err(Error::Runtime(
            format!(
                "correlation requires two lists of the same length, but they hold {} and {} numbers",
                left.len(),
                right.len()
            ),
            span,
        ));
    }
    if left.len() < 2 {
        return Err(Error::Runtime(
            "correlation requires at least two pairs of numbers".to_string(),
            span,
        ));
    }
    let left_scale = left
        .iter()
        .fold(0.0f64, |scale, value| scale.max(value.abs()));
    let right_scale = right
        .iter()
        .fold(0.0f64, |scale, value| scale.max(value.abs()));
    if left_scale == 0.0 || right_scale == 0.0 {
        return Err(Error::Runtime(
            "correlation has no answer when either list never varies".to_string(),
            span,
        ));
    }
    let left_mean = mean_of(left) / left_scale;
    let right_mean = mean_of(right) / right_scale;
    let mut numerator = 0.0;
    let mut left_squares = 0.0;
    let mut right_squares = 0.0;
    for (left_item, right_item) in left.iter().zip(right) {
        let left_delta = left_item / left_scale - left_mean;
        let right_delta = right_item / right_scale - right_mean;
        numerator += left_delta * right_delta;
        left_squares += left_delta * left_delta;
        right_squares += right_delta * right_delta;
    }
    if !numerator.is_finite() || !left_squares.is_finite() || !right_squares.is_finite() {
        return Err(Error::Runtime(
            "correlation is too large to hold as a finite number".to_string(),
            span,
        ));
    }
    if left_squares == 0.0 || right_squares == 0.0 {
        return Err(Error::Runtime(
            "correlation has no answer when either list never varies".to_string(),
            span,
        ));
    }
    // Rounding can put a perfect correlation a hair outside [-1, 1]; the
    // definition has no value there, so the answer is clamped rather than
    // allowed to state a correlation greater than one.
    let denominator = (left_squares * right_squares).sqrt();
    if !denominator.is_finite() {
        return Err(Error::Runtime(
            "correlation is too large to hold as a finite number".to_string(),
            span,
        ));
    }
    Ok((numerator / denominator).clamp(-1.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(texts: &[&str]) -> Vec<f64> {
        texts
            .iter()
            .map(|text| text.parse::<f64>().expect("test number"))
            .collect()
    }

    fn run(name: &str, args: &[Value]) -> Result<Value> {
        builtin(Span::new(1, 1), name, args)
            .map(|answer| answer.expect("name should be a statistics builtin"))
    }

    fn list(items: &[f64]) -> Value {
        Value::list(items.iter().copied().map(Value::Number).collect())
    }

    #[test]
    fn mean_and_median_agree_with_hand_computation() {
        let values = numbers(&["1", "2", "3", "4"]);
        assert_eq!(run("mean", &[list(&values)]).unwrap(), Value::Number(2.5));
        assert_eq!(run("median", &[list(&values)]).unwrap(), Value::Number(2.5));
        let odd = numbers(&["1", "2", "40"]);
        assert_eq!(run("median", &[list(&odd)]).unwrap(), Value::Number(2.0));
    }

    #[test]
    fn edge_statistics_refuse_an_empty_list() {
        for name in ["mean", "median", "mode", "variance", "standard_deviation"] {
            assert!(
                run(name, &[list(&[])]).is_err(),
                "{name} accepted an empty list"
            );
        }
        assert!(run("percentile", &[list(&[]), Value::Number(50.0)]).is_err());
    }

    #[test]
    fn mode_answers_every_tie_in_ascending_order() {
        let values = numbers(&["3", "1", "3", "1", "2"]);
        assert_eq!(
            run("mode", &[list(&values)]).unwrap(),
            Value::list(vec![Value::Number(1.0), Value::Number(3.0)])
        );
    }

    #[test]
    fn edge_mean_and_variance_do_not_overflow_on_large_finite_values() {
        let values = numbers(&["1e308", "1e308"]);
        assert_eq!(run("mean", &[list(&values)]).unwrap(), Value::Number(1e308));
        assert_eq!(
            run("variance", &[list(&values)]).unwrap(),
            Value::Number(0.0)
        );
        let maximum = numbers(&[
            "1.7976931348623157e308",
            "1.7976931348623157e308",
            "1.7976931348623157e308",
        ]);
        assert_eq!(
            run("mean", &[list(&maximum)]).unwrap(),
            Value::Number(f64::MAX)
        );
        let cancelling = numbers(&["1e308", "1e308", "-1e308", "-1e308", "1e-308"]);
        assert_eq!(
            run("mean", &[list(&cancelling)]).unwrap(),
            Value::Number(2e-309)
        );
    }

    #[test]
    fn edge_median_and_percentile_keep_a_subnormal_midpoint_alive() {
        // 5e-324 is the smallest positive `f64`, and halving it rounds to zero.
        // Averaging the two central values as `a / 2 + b / 2` therefore answered
        // 0 for a median that is 5e-324, one bit off the bottom of the range.
        let tiny = f64::from_bits(1);
        assert_eq!(tiny, 5e-324);
        assert_eq!(
            run("mean", &[list(&[tiny, tiny])]).unwrap(),
            Value::Number(tiny),
            "the mean already keeps the subnormal value"
        );
        assert_eq!(
            run("median", &[list(&[tiny, tiny])]).unwrap(),
            Value::Number(tiny),
            "the median of two equal subnormals must not underflow to zero"
        );
        assert_eq!(
            run("percentile", &[list(&[tiny, tiny]), Value::Number(50.0)]).unwrap(),
            Value::Number(tiny),
            "percentile interpolation must not underflow to zero"
        );
        // Two adjacent subnormals: their exact midpoint is 1.5 ULPs, which
        // ties to even and answers the upper neighbour, `next`. Fusing the
        // scale into the addition keeps the one-ULP span from underflowing
        // before it meets `tiny`, so the answer is `next`, not `tiny`.
        let next = f64::from_bits(2);
        assert_eq!(next, 1e-323);
        assert_eq!(
            run("median", &[list(&[tiny, next])]).unwrap(),
            Value::Number(next),
            "the adjacent-subnormal median rounds the 1.5-ULP midpoint to even"
        );
        assert_eq!(
            run("percentile", &[list(&[tiny, next]), Value::Number(50.0)]).unwrap(),
            Value::Number(next),
            "the adjacent-subnormal percentile rounds the 1.5-ULP midpoint to even"
        );
        // The exact midpoint of opposite-sign subnormals is zero, and it is
        // positive zero: the exact difference keeps the sign from collapsing
        // to `-0.0` through a rounded negative product.
        let midpoint = run("median", &[list(&[-tiny, tiny])]).unwrap();
        let ValueKind::Number(midpoint) = midpoint.kind() else {
            panic!("median should answer a number, got {midpoint:?}");
        };
        assert_eq!(midpoint, 0.0);
        assert!(
            midpoint.is_sign_positive(),
            "the midpoint of opposite-sign subnormals should be +0.0, got {midpoint:?}"
        );
    }

    #[test]
    fn edge_median_and_percentile_stay_finite_at_the_extremes() {
        // An even median near `f64::MAX` must not overflow to infinity, and a
        // pair that straddles zero must cancel rather than overflow.
        assert_eq!(
            run("median", &[list(&[f64::MAX, f64::MAX])]).unwrap(),
            Value::Number(f64::MAX)
        );
        assert_eq!(
            run("median", &[list(&[f64::MIN, f64::MIN])]).unwrap(),
            Value::Number(f64::MIN)
        );
        assert_eq!(
            run("median", &[list(&[f64::MIN, f64::MAX])]).unwrap(),
            Value::Number(0.0)
        );
        // Percentile interpolation on the same extremes stays finite and pins
        // both endpoints.
        for (rank, expected) in [(0.0, f64::MAX), (50.0, f64::MAX), (100.0, f64::MAX)] {
            assert_eq!(
                run(
                    "percentile",
                    &[list(&[f64::MAX, f64::MAX]), Value::Number(rank)]
                )
                .unwrap(),
                Value::Number(expected),
                "percentile at rank {rank} of the largest values"
            );
        }
        assert_eq!(
            run(
                "percentile",
                &[list(&[f64::MIN, f64::MAX]), Value::Number(50.0)]
            )
            .unwrap(),
            Value::Number(0.0),
            "the midpoint between the two extremes is zero"
        );
        let quarter = run(
            "percentile",
            &[list(&[f64::MIN, f64::MAX]), Value::Number(25.0)],
        )
        .unwrap();
        let ValueKind::Number(quarter) = quarter.kind() else {
            panic!("percentile should answer a number, got {quarter:?}");
        };
        assert!(quarter.is_finite(), "the quarter rank was {quarter}");
        // The exact quarter rank is -MAX/2; the literal is the reference value
        // independent of how the interpolation is written.
        assert_eq!(quarter, -8.988465674311579e307);
    }

    #[test]
    fn edge_statistics_refuse_a_non_finite_value_that_reaches_them() {
        // A program cannot make a `NaN` through arithmetic, but a value that
        // carries one must still be refused by the builtin rather than stored.
        for (bad, label) in [
            (f64::NAN, "NaN"),
            (f64::INFINITY, "infinity"),
            (f64::NEG_INFINITY, "-infinity"),
        ] {
            let expected = format!("{label} is not a finite number");
            let items = list(&[1.0, bad]);
            for name in ["mean", "median", "mode", "variance", "standard_deviation"] {
                let error = run(name, std::slice::from_ref(&items))
                    .expect_err(&format!("{name} should refuse {bad}"));
                assert_eq!(error.message(), expected, "{name} on {bad}");
            }
            // Odd-length median selects a middle element; the input check must
            // still refuse the non-finite value instead of sorting it last and
            // answering the middle finite value.
            let error = run("median", &[list(&[1.0, 2.0, bad])])
                .expect_err("odd-length median should refuse a non-finite value");
            assert_eq!(error.message(), expected);
            let error = run("percentile", &[list(&[bad, bad]), Value::Number(50.0)])
                .expect_err("percentile should refuse a non-finite value");
            assert_eq!(error.message(), expected);
            let error = run(
                "percentile",
                &[list(&[1.0, bad, 2.0]), Value::Number(100.0)],
            )
            .expect_err("percentile should refuse a non-finite value");
            assert_eq!(error.message(), expected);
            let error = run("correlation", &[items, list(&[1.0, 2.0])])
                .expect_err("correlation should refuse a non-finite value");
            assert_eq!(error.message(), expected);
            let error = run("correlation", &[list(&[1.0, 2.0]), list(&[1.0, bad])])
                .expect_err("correlation should refuse a non-finite right list");
            assert_eq!(error.message(), expected);
        }
    }

    #[test]
    fn variance_and_deviation_are_the_population_forms() {
        let values = numbers(&["2", "4", "4", "4", "5", "5", "7", "9"]);
        assert_eq!(
            run("variance", &[list(&values)]).unwrap(),
            Value::Number(4.0)
        );
        assert_eq!(
            run("standard_deviation", &[list(&values)]).unwrap(),
            Value::Number(2.0)
        );
    }

    #[test]
    fn percentile_interpolates_between_ranks() {
        let values = numbers(&["1", "2", "3", "4"]);
        assert_eq!(
            run("percentile", &[list(&values), Value::Number(25.0)]).unwrap(),
            Value::Number(1.75)
        );
        assert_eq!(
            run("percentile", &[list(&values), Value::Number(0.0)]).unwrap(),
            Value::Number(1.0)
        );
        assert_eq!(
            run("percentile", &[list(&values), Value::Number(100.0)]).unwrap(),
            Value::Number(4.0)
        );
    }

    #[test]
    fn edge_percentile_refuses_a_rank_outside_zero_to_one_hundred() {
        let values = numbers(&["1", "2"]);
        for rank in [-1.0, 101.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error = run("percentile", &[list(&values), Value::Number(rank)])
                .expect_err(&format!("percentile should refuse rank {rank}"));
            assert!(
                error.message().contains("0 to 100"),
                "rank {rank} should be refused by range, got: {}",
                error.message()
            );
        }
    }

    #[test]
    fn correlation_of_a_line_is_one_and_of_opposites_is_minus_one() {
        let x = numbers(&["1", "2", "3"]);
        let y = numbers(&["2", "4", "6"]);
        let rising = match run("correlation", &[list(&x), list(&y)]).unwrap().kind() {
            ValueKind::Number(number) => number,
            other => panic!("correlation should answer a number, got {other:?}"),
        };
        assert!((rising - 1.0).abs() < 1e-12, "the rising line was {rising}");
        let z = numbers(&["6", "4", "2"]);
        let falling = match run("correlation", &[list(&x), list(&z)]).unwrap().kind() {
            ValueKind::Number(number) => number,
            other => panic!("correlation should answer a number, got {other:?}"),
        };
        assert!(
            (falling + 1.0).abs() < 1e-12,
            "the falling line was {falling}"
        );
    }

    #[test]
    fn edge_correlation_does_not_overflow_on_very_large_finite_values() {
        let left = numbers(&["1e200", "-1e200"]);
        let right = numbers(&["1", "2"]);
        assert_eq!(
            run("correlation", &[list(&left), list(&right)]).unwrap(),
            Value::Number(-1.0)
        );
        let maximum = numbers(&["1.7976931348623157e308", "-1.7976931348623157e308"]);
        let answer = run("correlation", &[list(&maximum), list(&right)]).unwrap();
        let ValueKind::Number(answer) = answer.kind() else {
            panic!("correlation should answer a number, got {answer:?}");
        };
        assert!(
            (answer + 1.0).abs() < 1e-12,
            "the extreme falling line was {answer}"
        );
    }

    #[test]
    fn edge_correlation_refuses_a_flat_list_and_mismatched_lengths() {
        let flat = numbers(&["1", "1", "1"]);
        let rising = numbers(&["1", "2", "3"]);
        assert!(run("correlation", &[list(&flat), list(&rising)]).is_err());
        assert!(run("correlation", &[list(&flat), list(&[1.0, 2.0])]).is_err());
    }

    #[test]
    fn type_mismatch_is_a_runtime_error_naming_the_item() {
        let bad = Value::list(vec![Value::Number(1.0), Value::Text("two".to_string())]);
        let error = run("mean", &[bad]).expect_err("text in a number list should fail");
        assert!(error.to_string().contains("item 1 is text"), "{error}");
    }
}
