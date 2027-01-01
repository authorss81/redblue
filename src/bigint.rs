//! Arbitrary-precision signed integers for checked exact arithmetic.
//!
//! A `number` is an `f64` and is exact only for whole numbers up to `2^53`.
//! `BigInt` is the explicit promotion target for values that must stay exact
//! beyond that boundary: it holds a sign and a little-endian magnitude in base
//! `10^9`, so there is no fixed word limit and decimal text round-trips
//! without loss.

use std::cmp::Ordering;
use std::fmt;

/// The radix of one magnitude limb.
const BASE: u64 = 1_000_000_000;
/// The number of decimal digits in one limb.
const BASE_DIGITS: usize = 9;
/// The maximum number of base-`10^9` magnitude limbs a `BigInt` may hold.
///
/// A thousand limbs is up to 9,000 decimal digits — far past any practical
/// exact integer in source, while still bounding a single operation's time and
/// memory so repeated squaring cannot exhaust the host. Any operation whose
/// result would exceed this limit returns [`TOO_LARGE`] instead of growing
/// without bound.
pub const MAX_LIMBS: usize = 1_000;
/// The refusal message for a value past [`MAX_LIMBS`].
pub const TOO_LARGE: &str = "The bigint is too large";

/// An exact arbitrary-precision signed integer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BigInt {
    /// Whether the value is below zero. Zero is never negative.
    negative: bool,
    /// Magnitude limbs, least significant first, in base `10^9`.
    digits: Vec<u32>,
}

impl BigInt {
    /// The integer zero.
    pub fn zero() -> BigInt {
        BigInt {
            negative: false,
            digits: Vec::new(),
        }
    }

    /// The integer one.
    pub fn one() -> BigInt {
        BigInt {
            negative: false,
            digits: vec![1],
        }
    }

    /// Whether this is zero.
    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    /// Parses signed decimal integer text, with optional surrounding
    /// whitespace and a leading `+` or `-`.
    ///
    /// Only ASCII digits are accepted: a fractional point, an exponent and
    /// every other character are refused rather than guessed at.
    pub fn parse(text: &str) -> Result<BigInt, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("'' is not a bigint: it is empty".to_string());
        }
        let (negative, unsigned) = match text.as_bytes()[0] {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        if unsigned.is_empty() {
            return Err(format!("'{text}' is not a bigint: it has no digits"));
        }
        if !unsigned.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "'{text}' is not a bigint: only digits and a leading sign are allowed"
            ));
        }
        let unsigned = unsigned.trim_start_matches('0');
        if unsigned.is_empty() {
            return Ok(BigInt::zero());
        }
        if unsigned.len() > MAX_LIMBS * BASE_DIGITS {
            return Err(TOO_LARGE.to_string());
        }
        let mut digits = Vec::with_capacity(unsigned.len() / BASE_DIGITS + 1);
        let mut end = unsigned.len();
        while end > 0 {
            let start = end.saturating_sub(BASE_DIGITS);
            let mut limb = 0u32;
            for byte in unsigned.as_bytes()[start..end].iter() {
                limb = limb * 10 + u32::from(byte - b'0');
            }
            digits.push(limb);
            end = start;
        }
        let mut value = BigInt { negative, digits };
        value.normalize();
        Ok(value)
    }

    /// Converts a 64-bit signed integer exactly.
    pub fn from_i64(value: i64) -> BigInt {
        let negative = value < 0;
        let mut magnitude = value.unsigned_abs();
        let mut digits = Vec::new();
        while magnitude > 0 {
            digits.push((magnitude % BASE) as u32);
            magnitude /= BASE;
        }
        let mut answer = BigInt { negative, digits };
        answer.normalize();
        answer
    }

    /// Converts a 128-bit signed integer exactly.
    pub fn from_i128(value: i128) -> BigInt {
        let negative = value < 0;
        let mut magnitude = value.unsigned_abs();
        let mut digits = Vec::new();
        while magnitude > 0 {
            digits.push((magnitude % BASE as u128) as u32);
            magnitude /= BASE as u128;
        }
        let mut answer = BigInt { negative, digits };
        answer.normalize();
        answer
    }

    /// The `i128` this integer fits in, or `None` when it is outside the range.
    pub fn to_i128(&self) -> Option<i128> {
        let mut magnitude = 0u128;
        for &limb in self.digits.iter().rev() {
            magnitude = magnitude
                .checked_mul(BASE as u128)?
                .checked_add(u128::from(limb))?;
        }
        if self.negative {
            if magnitude == i128::MAX as u128 + 1 {
                Some(i128::MIN)
            } else if magnitude <= i128::MAX as u128 {
                Some(-(magnitude as i128))
            } else {
                None
            }
        } else if magnitude <= i128::MAX as u128 {
            Some(magnitude as i128)
        } else {
            None
        }
    }

    /// Converts a finite whole `f64` to the exact integer it holds.
    ///
    /// The conversion is explicit and checked: a fraction, `NaN` or an
    /// infinity has no exact integer value and is refused.
    pub fn from_f64(number: f64) -> Result<BigInt, String> {
        if !number.is_finite() {
            return Err(format!(
                "{} is not a finite whole number a bigint can hold",
                number
            ));
        }
        if number.fract() != 0.0 {
            return Err(format!(
                "{number} is not a whole number; convert explicitly with bigint.from_text"
            ));
        }
        BigInt::parse(&format!("{number:.0}"))
    }

    /// The nearest `f64` to this integer.
    ///
    /// This conversion can lose precision or overflow to an infinity, which is
    /// why it is a named function rather than an implicit coercion.
    pub fn to_f64(&self) -> f64 {
        let magnitude = self
            .digits
            .iter()
            .rev()
            .fold(0.0, |acc, &limb| acc * BASE as f64 + f64::from(limb));
        if self.negative {
            -magnitude
        } else {
            magnitude
        }
    }

    /// The magnitude limbs, least significant first, in base `10^9`.
    pub fn limbs(&self) -> &[u32] {
        &self.digits
    }

    /// The absolute value.
    pub fn abs(&self) -> BigInt {
        BigInt {
            negative: false,
            digits: self.digits.clone(),
        }
    }

    /// The negation.
    pub fn negated(&self) -> BigInt {
        if self.is_zero() {
            BigInt::zero()
        } else {
            BigInt {
                negative: !self.negative,
                digits: self.digits.clone(),
            }
        }
    }

    /// The sign of the value: `-1`, `0` or `1`.
    pub fn signum(&self) -> i8 {
        if self.is_zero() {
            0
        } else if self.negative {
            -1
        } else {
            1
        }
    }

    /// Exact addition, refusing a result past [`MAX_LIMBS`].
    pub fn add(&self, other: &BigInt) -> Result<BigInt, String> {
        if self.negative == other.negative {
            let mut answer = BigInt {
                negative: self.negative,
                digits: add_mag(&self.digits, &other.digits),
            };
            answer.normalize();
            answer.checked_size()
        } else {
            match cmp_mag(&self.digits, &other.digits) {
                Ordering::Equal => Ok(BigInt::zero()),
                Ordering::Greater => {
                    let mut answer = BigInt {
                        negative: self.negative,
                        digits: sub_mag(&self.digits, &other.digits),
                    };
                    answer.normalize();
                    answer.checked_size()
                }
                Ordering::Less => {
                    let mut answer = BigInt {
                        negative: other.negative,
                        digits: sub_mag(&other.digits, &self.digits),
                    };
                    answer.normalize();
                    answer.checked_size()
                }
            }
        }
    }

    /// Exact subtraction, refusing a result past [`MAX_LIMBS`].
    pub fn sub(&self, other: &BigInt) -> Result<BigInt, String> {
        self.add(&other.negated())
    }

    /// Exact multiplication, refusing a result past [`MAX_LIMBS`].
    pub fn mul(&self, other: &BigInt) -> Result<BigInt, String> {
        if self.is_zero() || other.is_zero() {
            return Ok(BigInt::zero());
        }
        let mut answer = BigInt {
            negative: self.negative != other.negative,
            digits: mul_mag(&self.digits, &other.digits),
        };
        answer.normalize();
        answer.checked_size()
    }

    /// Exact truncating quotient, refusing division by zero.
    pub fn quotient(&self, other: &BigInt) -> Result<BigInt, String> {
        if other.is_zero() {
            return Err("Division by zero".to_string());
        }
        if self.is_zero() {
            return Ok(BigInt::zero());
        }
        let (quotient, _) = divmod_mag(&self.digits, &other.digits);
        let mut answer = BigInt {
            negative: self.negative != other.negative,
            digits: quotient,
        };
        answer.normalize();
        Ok(answer)
    }

    /// Exact remainder with the dividend's sign, refusing division by zero.
    pub fn remainder(&self, other: &BigInt) -> Result<BigInt, String> {
        if other.is_zero() {
            return Err("Modulo by zero".to_string());
        }
        if self.is_zero() {
            return Ok(BigInt::zero());
        }
        let (_, remainder) = divmod_mag(&self.digits, &other.digits);
        let mut answer = BigInt {
            negative: self.negative,
            digits: remainder,
        };
        answer.normalize();
        Ok(answer)
    }

    fn checked_size(self) -> Result<BigInt, String> {
        if self.digits.len() > MAX_LIMBS {
            Err(TOO_LARGE.to_string())
        } else {
            Ok(self)
        }
    }

    fn normalize(&mut self) {
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
        if self.digits.is_empty() {
            self.negative = false;
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &BigInt) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &BigInt) -> Ordering {
        match (self.negative, other.negative) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => cmp_mag(&self.digits, &other.digits),
            (true, true) => cmp_mag(&other.digits, &self.digits),
        }
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return write!(f, "0");
        }
        if self.negative {
            write!(f, "-")?;
        }
        let last = self.digits.len() - 1;
        write!(f, "{}", self.digits[last])?;
        for limb in self.digits[..last].iter().rev() {
            write!(f, "{limb:0width$}", width = BASE_DIGITS)?;
        }
        Ok(())
    }
}

fn cmp_mag(left: &[u32], right: &[u32]) -> Ordering {
    if left.len() != right.len() {
        return left.len().cmp(&right.len());
    }
    for (a, b) in left.iter().rev().zip(right.iter().rev()) {
        if a != b {
            return a.cmp(b);
        }
    }
    Ordering::Equal
}

fn add_mag(left: &[u32], right: &[u32]) -> Vec<u32> {
    let length = left.len().max(right.len());
    let mut result = Vec::with_capacity(length + 1);
    let mut carry = 0u64;
    for index in 0..length {
        let a = u64::from(left.get(index).copied().unwrap_or(0));
        let b = u64::from(right.get(index).copied().unwrap_or(0));
        let sum = a + b + carry;
        result.push((sum % BASE) as u32);
        carry = sum / BASE;
    }
    if carry > 0 {
        result.push(carry as u32);
    }
    result
}

/// Magnitude subtraction, requiring `left >= right`.
fn sub_mag(left: &[u32], right: &[u32]) -> Vec<u32> {
    let mut result = Vec::with_capacity(left.len());
    let mut borrow = 0i64;
    for (index, &limb) in left.iter().enumerate() {
        let a = i64::from(limb);
        let b = i64::from(right.get(index).copied().unwrap_or(0));
        let mut difference = a - b - borrow;
        if difference < 0 {
            difference += BASE as i64;
            borrow = 1;
        } else {
            borrow = 0;
        }
        result.push(difference as u32);
    }
    while result.last() == Some(&0) {
        result.pop();
    }
    result
}

fn mul_mag(left: &[u32], right: &[u32]) -> Vec<u32> {
    let mut result = vec![0u32; left.len() + right.len() + 1];
    for (i, &a) in left.iter().enumerate() {
        let a = u64::from(a);
        if a == 0 {
            continue;
        }
        let mut carry = 0u64;
        for (j, &b) in right.iter().enumerate() {
            let current = u64::from(result[i + j]) + a * u64::from(b) + carry;
            result[i + j] = (current % BASE) as u32;
            carry = current / BASE;
        }
        let mut k = i + right.len();
        while carry > 0 {
            let current = u64::from(result[k]) + carry;
            result[k] = (current % BASE) as u32;
            carry = current / BASE;
            k += 1;
        }
    }
    while result.last() == Some(&0) {
        result.pop();
    }
    result
}

fn mul_mag_small(value: &[u32], factor: u32) -> Vec<u32> {
    if factor == 0 || value.is_empty() {
        return Vec::new();
    }
    let mut result = Vec::with_capacity(value.len() + 1);
    let mut carry = 0u64;
    for &limb in value {
        let current = u64::from(limb) * u64::from(factor) + carry;
        result.push((current % BASE) as u32);
        carry = current / BASE;
    }
    if carry > 0 {
        result.push(carry as u32);
    }
    result
}

fn divmod_mag(dividend: &[u32], divisor: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let mut quotient = vec![0u32; dividend.len()];
    let mut remainder: Vec<u32> = Vec::new();
    for index in (0..dividend.len()).rev() {
        // remainder = remainder * BASE + dividend[index]
        remainder.insert(0, dividend[index]);
        while remainder.last() == Some(&0) {
            remainder.pop();
        }
        if cmp_mag(&remainder, divisor) == Ordering::Less {
            continue;
        }
        let mut low = 1u32;
        let mut high = (BASE - 1) as u32;
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            let product = mul_mag_small(divisor, mid);
            if cmp_mag(&product, &remainder) != Ordering::Greater {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let product = mul_mag_small(divisor, low);
        remainder = sub_mag(&remainder, &product);
        quotient[index] = low;
    }
    while quotient.last() == Some(&0) {
        quotient.pop();
    }
    while remainder.last() == Some(&0) {
        remainder.pop();
    }
    (quotient, remainder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_parse_and_display_round_trip_boundaries() {
        for text in [
            "0",
            "-0",
            "1",
            "-1",
            "9007199254740993",
            "-9007199254740993",
            "999999999999999999",
            "1000000000000000000",
            "1234567890123456789012345678901234567890",
        ] {
            let parsed = BigInt::parse(text).expect("integer text parses");
            let expected = text.trim_start_matches('-').trim_start_matches('0');
            let actual = parsed.to_string();
            if expected.is_empty() {
                assert_eq!(actual, "0");
            } else if text.starts_with('-') {
                assert_eq!(actual, format!("-{expected}"));
            } else {
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn arithmetic_and_division_match_hand_computed_values() {
        let a = BigInt::parse("9007199254740993").unwrap();
        let b = BigInt::parse("1").unwrap();
        assert_eq!(a.add(&b).unwrap().to_string(), "9007199254740994");
        assert_eq!(a.sub(&b).unwrap().to_string(), "9007199254740992");
        assert_eq!(
            BigInt::from_i64(-7)
                .quotient(&BigInt::from_i64(2))
                .unwrap()
                .to_string(),
            "-3"
        );
        assert_eq!(
            BigInt::from_i64(-7)
                .remainder(&BigInt::from_i64(2))
                .unwrap()
                .to_string(),
            "-1"
        );
        assert_eq!(
            BigInt::from_i64(2)
                .mul(&BigInt::from_i64(10))
                .unwrap()
                .to_string(),
            "20"
        );
    }

    #[test]
    fn edge_division_and_modulo_by_zero_are_refused() {
        assert_eq!(
            BigInt::one().quotient(&BigInt::zero()).unwrap_err(),
            "Division by zero"
        );
        assert_eq!(
            BigInt::one().remainder(&BigInt::zero()).unwrap_err(),
            "Modulo by zero"
        );
    }

    #[test]
    fn edge_results_past_the_limb_cap_are_refused() {
        let largest_text = "9".repeat(MAX_LIMBS * BASE_DIGITS);
        let largest = BigInt::parse(&largest_text).expect("the cap itself is accepted");
        assert_eq!(largest.limbs().len(), MAX_LIMBS);
        assert_eq!(largest.mul(&BigInt::from_i64(10)).unwrap_err(), TOO_LARGE);
        assert_eq!(largest.add(&BigInt::one()).unwrap_err(), TOO_LARGE);
        let over_text = "9".repeat(MAX_LIMBS * BASE_DIGITS + 1);
        assert_eq!(BigInt::parse(&over_text).unwrap_err(), TOO_LARGE);
    }
}
