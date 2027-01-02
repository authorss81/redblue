//! Exact base-10 arithmetic for money and other fractional quantities that an
//! `f64` cannot hold.
//!
//! A `Decimal` is a signed integer mantissa and a decimal scale: the value is
//! `mantissa / 10^scale`. Addition, subtraction, multiplication and remainder
//! are exact while the result fits; a result that needs more than
//! [`MAX_SCALE`] fractional digits, or that leaves the `i128` mantissa, is a
//! runtime error rather than a silently rounded value.
//!
//! Division is the one operation that cannot always be exact: `1 / 3` has no
//! finite decimal expansion. It is answered to [`MAX_SCALE`] places, rounded
//! half away from zero, which is stated in SPEC.md and is what
//! `edge_decimal_division_that_does_not_terminate` pins.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use crate::bigint::BigInt;

/// The most fractional digits an ordinary decimal holds.
///
/// 18 is enough for every currency in use (a 64-bit cent count covers trillions)
/// while keeping `10^18` inside an `i128` with room for whole digits. A text or
/// product that needs more is refused, because rounding it without being asked
/// would be the same silent loss this type exists to prevent.
pub const MAX_SCALE: u32 = 18;

/// The most fractional digits `decimal.quantize` will hold using the
/// `BigInt`-backed mantissa for scales above [`MAX_SCALE`].
pub const MAX_PRECISION: u32 = 1000;

/// An explicit tie-breaking rule for decimal rounding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundingMode {
    /// Ties go to the even neighbour (banker's rounding).
    HalfEven,
    /// Ties go away from zero.
    HalfUp,
    /// Ties go toward zero.
    HalfDown,
    /// Truncate toward zero.
    Down,
    /// Round away from zero when there is any remainder.
    Up,
    /// Round toward negative infinity.
    Floor,
    /// Round toward positive infinity.
    Ceil,
}

impl RoundingMode {
    /// Reads a rounding mode by its Redblue spelling.
    pub fn parse(name: &str) -> Result<RoundingMode, String> {
        match name {
            "half_even" => Ok(RoundingMode::HalfEven),
            "half_up" => Ok(RoundingMode::HalfUp),
            "half_down" => Ok(RoundingMode::HalfDown),
            "down" => Ok(RoundingMode::Down),
            "up" => Ok(RoundingMode::Up),
            "floor" => Ok(RoundingMode::Floor),
            "ceil" => Ok(RoundingMode::Ceil),
            other => Err(format!(
                "'{other}' is not a rounding mode; use half_even, half_up, \
                 half_down, down, up, floor or ceil"
            )),
        }
    }
}

/// An exact base-10 number.
///
/// The ordinary representation is an `i128` mantissa at a scale up to
/// [`MAX_SCALE`]. A `quantize` request for a finer scale uses `wide` to hold a
/// `BigInt` mantissa exactly, so precision above eighteen places is bounded
/// only by [`MAX_PRECISION`].
#[derive(Debug, Clone)]
pub struct Decimal {
    mantissa: i128,
    scale: u32,
    wide: Option<BigInt>,
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        if let (Some(left), Some(right)) =
            (self.canonical_small_parts(), other.canonical_small_parts())
        {
            return left == right;
        }
        self.canonical_parts() == other.canonical_parts()
    }
}

impl Eq for Decimal {}

impl Hash for Decimal {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if let Some((negative, magnitude, scale)) = self.canonical_small_parts() {
            let mut buffer = [0u8; 39];
            let digits = decimal_digits(magnitude, &mut buffer);
            negative.hash(state);
            digits.hash(state);
            scale.hash(state);
            return;
        }
        let (negative, digits, scale) = self.canonical_parts();
        negative.hash(state);
        digits.as_bytes().hash(state);
        scale.hash(state);
    }
}

impl Decimal {
    /// A decimal from an integer mantissa and a scale, normalized so that
    /// `Decimal::new(10, 1)` and `Decimal::new(1, 0)` are the same value.
    pub fn new(mantissa: i128, scale: u32) -> Result<Decimal, String> {
        let normalized = Self::normalize(mantissa, scale);
        if normalized.scale > MAX_SCALE {
            return Err(format!(
                "a decimal can have at most {MAX_SCALE} places after the point, but this one has {}",
                normalized.scale
            ));
        }
        Ok(normalized)
    }

    /// The integer zero.
    pub fn zero() -> Decimal {
        Decimal {
            mantissa: 0,
            scale: 0,
            wide: None,
        }
    }

    fn is_negative(&self) -> bool {
        match &self.wide {
            Some(value) => value.signum() < 0,
            None => self.mantissa < 0,
        }
    }

    fn magnitude_digits(&self) -> String {
        match &self.wide {
            Some(value) => value.abs().to_string(),
            None => self.mantissa.unsigned_abs().to_string(),
        }
    }

    fn canonical_small_parts(&self) -> Option<(bool, u128, u32)> {
        if self.wide.is_some() {
            return None;
        }
        if self.mantissa == 0 {
            return Some((false, 0, 0));
        }
        let negative = self.mantissa < 0;
        let mut magnitude = self.mantissa.unsigned_abs();
        let mut scale = self.scale;
        while scale > 0 && magnitude % 10 == 0 {
            magnitude /= 10;
            scale -= 1;
        }
        Some((negative, magnitude, scale))
    }

    fn canonical_parts(&self) -> (bool, String, u32) {
        if self.is_zero() {
            return (false, "0".to_string(), 0);
        }
        let mut digits = self.magnitude_digits();
        let mut scale = self.scale;
        while scale > 0 && digits.ends_with('0') {
            digits.pop();
            scale -= 1;
        }
        (self.is_negative(), digits, scale)
    }

    /// The decimal text without trailing fractional zeros, so two numerically
    /// equal decimals have one representation key.
    pub fn canonical_text(&self) -> String {
        let mut text = self.to_string();
        if text.contains('.') {
            while text.ends_with('0') {
                text.pop();
            }
            if text.ends_with('.') {
                text.pop();
            }
        }
        if text == "-0" {
            text = "0".to_string();
        }
        text
    }

    fn signed_mantissa(&self) -> BigInt {
        match &self.wide {
            Some(value) => value.clone(),
            None => BigInt::from_i128(self.mantissa),
        }
    }

    fn uses_wide_precision(&self) -> bool {
        self.wide.is_some() || self.scale > MAX_SCALE
    }

    fn from_big(
        mut value: BigInt,
        mut scale: u32,
        normalize: bool,
        max_scale: u32,
        message: &str,
    ) -> Result<Decimal, String> {
        if normalize {
            let ten = BigInt::from_i64(10);
            while scale > 0 && !value.is_zero() {
                let remainder = value.remainder(&ten)?;
                if !remainder.is_zero() {
                    break;
                }
                value = value.quotient(&ten)?;
                scale -= 1;
            }
        }
        if scale > max_scale {
            return Err(format!(
                "{message}; a decimal can have at most {max_scale} places after the point, but this one has {scale}"
            ));
        }
        if value.is_zero() {
            if !normalize && scale > 0 {
                return Ok(Decimal {
                    mantissa: 0,
                    scale,
                    wide: None,
                });
            }
            return Ok(Decimal::zero());
        }
        match value.to_i128() {
            Some(mantissa) => Ok(Decimal {
                mantissa,
                scale,
                wide: None,
            }),
            None => Ok(Decimal {
                mantissa: 0,
                scale,
                wide: Some(value),
            }),
        }
    }

    fn apply_rounding(
        quotient: BigInt,
        remainder: BigInt,
        denominator: &BigInt,
        mode: RoundingMode,
        negative: bool,
    ) -> Result<BigInt, String> {
        if remainder.is_zero() {
            return Ok(quotient);
        }
        let twice = remainder.add(&remainder)?;
        let half_cmp = twice.cmp(denominator);
        let increment = match mode {
            RoundingMode::Down => false,
            RoundingMode::Up => true,
            RoundingMode::Floor => negative,
            RoundingMode::Ceil => !negative,
            RoundingMode::HalfUp => half_cmp != Ordering::Less,
            RoundingMode::HalfDown => half_cmp == Ordering::Greater,
            RoundingMode::HalfEven => match half_cmp {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => {
                    let two = BigInt::from_i64(2);
                    !quotient.remainder(&two)?.is_zero()
                }
            },
        };
        if increment {
            quotient.add(&BigInt::one())
        } else {
            Ok(quotient)
        }
    }

    fn round_to_mode(
        &self,
        places: u32,
        mode: RoundingMode,
        preserve_scale: bool,
        max_scale: u32,
    ) -> Result<Decimal, String> {
        if places > max_scale {
            return Err(format!(
                "a decimal can have at most {max_scale} places after the point, but this one has {places}"
            ));
        }
        let signed = self.signed_mantissa();
        let negative = signed.signum() < 0;
        let magnitude = signed.abs();
        let rounded = if places >= self.scale {
            let shift = places - self.scale;
            if shift == 0 {
                magnitude
            } else {
                magnitude.mul(&pow10_big(shift)?)?
            }
        } else {
            let divisor = pow10_big(self.scale - places)?;
            let quotient = magnitude.quotient(&divisor)?;
            let remainder = magnitude.remainder(&divisor)?;
            Self::apply_rounding(quotient, remainder, &divisor, mode, negative)?
        };
        let signed_result = if negative && !rounded.is_zero() {
            rounded.negated()
        } else {
            rounded
        };
        Self::from_big(
            signed_result,
            places,
            !preserve_scale,
            max_scale,
            "the rounded decimal is too large to hold",
        )
    }

    /// Rounds to `places` fractional digits using `mode`, normalizing trailing
    /// zeros. Ordinary rounding holds at most [`MAX_SCALE`] places; only
    /// [`quantized_with_mode`](Self::quantized_with_mode) fixes a wider scale.
    pub fn rounded_with_mode(&self, places: u32, mode: RoundingMode) -> Result<Decimal, String> {
        self.round_to_mode(places, mode, false, MAX_SCALE)
    }

    /// Rounds to `places` fractional digits using `mode`, keeping exactly that
    /// many places. Scales above [`MAX_SCALE`] use the `BigInt`-backed
    /// mantissa.
    pub fn quantized_with_mode(&self, places: u32, mode: RoundingMode) -> Result<Decimal, String> {
        self.round_to_mode(places, mode, true, MAX_PRECISION)
    }

    /// Parses ordinary decimal text such as `12`, `-0.75` or `+3.140`.
    ///
    /// Leading and trailing whitespace is ignored. An exponent, a second point
    /// and a scale past [`MAX_SCALE`] are refused by name rather than guessed
    /// at.
    pub fn parse(text: &str) -> Result<Decimal, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("'' is not a decimal: it is empty".to_string());
        }
        if text.contains(['e', 'E']) {
            return Err(format!(
                "'{text}' is not a decimal: an exponent has no exact decimal scale here"
            ));
        }

        let (negative, unsigned) = match text.as_bytes()[0] {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        if unsigned.is_empty() {
            return Err(format!("'{text}' is not a decimal"));
        }

        let mut parts = unsigned.split('.');
        let whole = parts.next().unwrap_or("");
        let fraction = parts.next();
        if parts.next().is_some() {
            return Err(format!(
                "'{text}' is not a decimal: it has more than one point"
            ));
        }
        if whole.is_empty() && fraction.is_none_or(str::is_empty) {
            return Err(format!("'{text}' is not a decimal"));
        }
        if !whole.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "'{text}' is not a decimal: only digits, a sign and one point are allowed"
            ));
        }
        let fraction = fraction.unwrap_or("").trim_end_matches('0');
        if !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "'{text}' is not a decimal: only digits, a sign and one point are allowed"
            ));
        }
        let scale = fraction.len() as u32;
        if scale > MAX_SCALE {
            return Err(format!(
                "'{text}' has {scale} places after the point; a decimal can have at most {MAX_SCALE}"
            ));
        }

        let mut magnitude = 0u128;
        for digit in whole.bytes().chain(fraction.bytes()) {
            magnitude = magnitude
                .checked_mul(10)
                .and_then(|value| value.checked_add(u128::from(digit - b'0')))
                .ok_or_else(|| format!("'{text}' is too large to hold as a decimal"))?;
        }
        let mantissa = mantissa_from_magnitude(
            negative,
            magnitude,
            &format!("'{text}' is too large to hold as a decimal"),
        )?;
        Decimal::new(mantissa, scale)
    }

    /// The decimal a finite `f64` rounds to when written as its shortest
    /// round-tripping text.
    ///
    /// This conversion is deliberately named rather than implicit: an `f64`
    /// such as `0.1` is not exactly one tenth, so `decimal.from_number(0.1)` is
    /// a lossy request a program has to make explicitly. Arithmetic that mixes
    /// a decimal with a number is refused, so that loss can never happen by
    /// accident.
    pub fn from_f64(number: f64) -> Result<Decimal, String> {
        if !number.is_finite() {
            return Err(format!("{number} is not a finite number"));
        }
        Decimal::parse(&format!("{number}"))
    }

    /// The `f64` this decimal is closest to, for an explicit conversion back.
    ///
    /// The conversion is lossy when the decimal needs more precision than an
    /// `f64` has or than its shortest text round-trips, which is why it is a
    /// named function and never an implicit coercion.
    pub fn to_f64(&self) -> f64 {
        // Go through the exact decimal text so the mantissa and the scale are
        // never separately rounded or overflowed to `inf`: `inf / inf` would be
        // `NaN` for a scale above 308. Rust's decimal float parser rounds the
        // full value and answers `0.0` on underflow or `±inf` on overflow.
        self.to_string().parse::<f64>().unwrap_or_else(|_| {
            debug_assert!(false, "Display emitted unparseable decimal text");
            if self.is_zero() {
                0.0
            } else if self.is_negative() {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        })
    }

    /// Calls `action` with the canonical decimal text, using a stack buffer
    /// for the ordinary `i128` representation so key hashing does not allocate.
    pub fn with_canonical_text<R>(&self, action: impl FnOnce(&str) -> R) -> R {
        if let Some((negative, magnitude, scale)) = self.canonical_small_parts() {
            let mut digit_buffer = [0u8; 39];
            let digits = decimal_digits(magnitude, &mut digit_buffer);
            let mut text = [0u8; 1100];
            let mut used = 0;
            if negative {
                text[used] = b'-';
                used += 1;
            }
            let scale = scale as usize;
            if scale == 0 {
                text[used..used + digits.len()].copy_from_slice(digits);
                used += digits.len();
            } else if digits.len() <= scale {
                text[used] = b'0';
                text[used + 1] = b'.';
                used += 2;
                let zeros = scale - digits.len();
                text[used..used + zeros].fill(b'0');
                used += zeros;
                text[used..used + digits.len()].copy_from_slice(digits);
                used += digits.len();
            } else {
                let split = digits.len() - scale;
                text[used..used + split].copy_from_slice(&digits[..split]);
                used += split;
                text[used] = b'.';
                used += 1;
                text[used..used + digits.len() - split].copy_from_slice(&digits[split..]);
                used += digits.len() - split;
            }
            let rendered = std::str::from_utf8(&text[..used])
                .expect("canonical decimal text is ASCII digits, sign and point");
            return action(rendered);
        }
        action(&self.canonical_text())
    }

    /// The decimal as text, without trailing fractional zeros.
    pub fn text(&self) -> String {
        self.to_string()
    }

    fn aligned_sum(&self, other: &Decimal, subtract: bool) -> Result<Decimal, String> {
        let scale = self.scale.max(other.scale);
        let left = self.signed_mantissa();
        let left = if self.scale == scale {
            left
        } else {
            left.mul(&pow10_big(scale - self.scale)?)?
        };
        let right = other.signed_mantissa();
        let right = if other.scale == scale {
            right
        } else {
            right.mul(&pow10_big(scale - other.scale)?)?
        };
        let total = if subtract {
            left.sub(&right)?
        } else {
            left.add(&right)?
        };
        Decimal::from_big(
            total,
            scale,
            true,
            MAX_PRECISION,
            "the decimal sum is too large to hold",
        )
    }

    /// `self + other`, exact.
    ///
    /// Aligning a wide-mantissa operand to the other's scale can overflow
    /// before the two values cancel, so the sum is accumulated as signed
    /// decimal digits and only the final value has to fit.
    pub fn sum_with(&self, other: Decimal) -> Result<Decimal, String> {
        if self.uses_wide_precision() || other.uses_wide_precision() {
            return self.aligned_sum(&other, false);
        }
        let scale = self.scale.max(other.scale);
        let mut total = SignedDigits::zero();
        total.add(self.mantissa, (scale - self.scale) as usize);
        total.add(other.mantissa, (scale - other.scale) as usize);
        total.into_decimal(scale)
    }

    /// `self - other`, exact.
    ///
    /// Like [`sum_with`](Self::sum_with), cancellation happens before the
    /// result is checked against the `i128` range.
    pub fn difference(&self, other: Decimal) -> Result<Decimal, String> {
        if self.uses_wide_precision() || other.uses_wide_precision() {
            return self.aligned_sum(&other, true);
        }
        let scale = self.scale.max(other.scale);
        let mut total = SignedDigits::zero();
        total.add(self.mantissa, (scale - self.scale) as usize);
        total.subtract(other.mantissa, (scale - other.scale) as usize);
        total.into_decimal(scale)
    }

    /// `self * other`, exact while the mantissa fits and the scale is at most
    /// [`MAX_SCALE`], or at most [`MAX_PRECISION`] when an operand already
    /// uses the wide representation.
    pub fn product(&self, other: Decimal) -> Result<Decimal, String> {
        if self.uses_wide_precision() || other.uses_wide_precision() {
            let scale = self.scale.checked_add(other.scale).ok_or_else(|| {
                "the decimal product needs too many places after the point".to_string()
            })?;
            let product = self.signed_mantissa().mul(&other.signed_mantissa())?;
            return Decimal::from_big(
                product,
                scale,
                true,
                MAX_PRECISION,
                "the decimal product is too large to hold",
            );
        }
        let negative = (self.mantissa < 0) != (other.mantissa < 0);
        let mut magnitude =
            Wide::product(self.mantissa.unsigned_abs(), other.mantissa.unsigned_abs());
        let mut scale = self.scale.checked_add(other.scale).ok_or_else(|| {
            "the decimal product needs too many places after the point".to_string()
        })?;
        while scale > 0 {
            let mut reduced = magnitude;
            if reduced.divide_small(10) != 0 {
                break;
            }
            magnitude = reduced;
            scale -= 1;
        }
        if scale > MAX_SCALE {
            return Err(format!(
                "the decimal product needs {scale} places after the point; a decimal can have at most {MAX_SCALE}"
            ));
        }
        let magnitude = magnitude
            .to_u128()
            .ok_or_else(|| "the decimal product is too large to hold".to_string())?;
        let mantissa = mantissa_from_magnitude(
            negative,
            magnitude,
            "the decimal product is too large to hold",
        )?;
        Ok(Decimal {
            mantissa,
            scale,
            wide: None,
        })
    }

    /// `self / other`, to [`MAX_SCALE`] places rounded half away from zero.
    pub fn quotient(&self, other: Decimal) -> Result<Decimal, String> {
        if self.uses_wide_precision() || other.uses_wide_precision() {
            return self.divide_with_mode(other, RoundingMode::HalfUp);
        }
        if other.mantissa == 0 {
            return Err("Division by zero".to_string());
        }
        // result = (a.mant / 10^a.scale) / (b.mant / 10^b.scale)
        //        = a.mant * 10^(b.scale - a.scale) / b.mant
        // The result mantissa at `MAX_SCALE` is that ratio times 10^MAX_SCALE.
        // Since `a.scale <= MAX_SCALE`, that exponent is never negative, so
        // only the numerator needs to be wider than an `i128`.
        let exponent = other.scale + MAX_SCALE - self.scale;
        let numerator = Wide::product(self.mantissa.unsigned_abs(), pow10_wide(exponent)?);
        let denominator = other.mantissa.unsigned_abs();
        let (mut mantissa, remainder) = numerator.divide(denominator);
        // Half away from zero: a remainder of exactly half rounds up in
        // magnitude, and anything more does too.
        if remainder.saturating_mul(2) >= denominator {
            mantissa.increment();
        }
        let mut scale = MAX_SCALE;
        while scale > 0 {
            let mut reduced = mantissa;
            if reduced.divide_small(10) != 0 {
                break;
            }
            mantissa = reduced;
            scale -= 1;
        }
        let magnitude = mantissa
            .to_u128()
            .ok_or_else(|| "the decimal quotient is too large to hold".to_string())?;
        let negative = (self.mantissa < 0) != (other.mantissa < 0);
        let mantissa = mantissa_from_magnitude(
            negative,
            magnitude,
            "the decimal quotient is too large to hold",
        )?;
        Decimal::new(mantissa, scale)
    }

    /// `self / other`, rounded at [`MAX_SCALE`] places with an explicit tie
    /// rule.
    pub fn divide_with_mode(&self, other: Decimal, mode: RoundingMode) -> Result<Decimal, String> {
        if other.is_zero() {
            return Err("Division by zero".to_string());
        }
        let target = MAX_SCALE;
        if self.is_zero() {
            return Ok(Decimal::zero());
        }
        let negative = self.is_negative() != other.is_negative();
        let left = self.signed_mantissa().abs();
        let right = other.signed_mantissa().abs();
        let exponent = i64::from(other.scale) + i64::from(target) - i64::from(self.scale);
        let (numerator, denominator) = if exponent >= 0 {
            (left.mul(&pow10_big(exponent as u32)?)?, right)
        } else {
            (left, right.mul(&pow10_big((-exponent) as u32)?)?)
        };
        let quotient = numerator.quotient(&denominator)?;
        let remainder = numerator.remainder(&denominator)?;
        let rounded = Decimal::apply_rounding(quotient, remainder, &denominator, mode, negative)?;
        let signed = if negative && !rounded.is_zero() {
            rounded.negated()
        } else {
            rounded
        };
        Decimal::from_big(
            signed,
            target,
            true,
            MAX_SCALE,
            "the decimal quotient is too large to hold",
        )
    }

    /// `self % other`, exact.
    ///
    /// The aligned dividend or divisor can need more than an `i128` even when
    /// the remainder fits, so this uses wide arithmetic rather than scaling
    /// both operands first. The remainder is smaller than one of the two
    /// unaligned mantissas, which is always an `i128`, so the answer fits.
    pub fn remainder(&self, other: Decimal) -> Result<Decimal, String> {
        if other.is_zero() {
            return Err("Modulo by zero".to_string());
        }
        if self.uses_wide_precision() || other.uses_wide_precision() {
            let scale = self.scale.max(other.scale);
            let negative = self.is_negative();
            let left = self.signed_mantissa().abs();
            let right = other.signed_mantissa().abs();
            let remainder = if self.scale >= other.scale {
                let aligned = right.mul(&pow10_big(self.scale - other.scale)?)?;
                left.remainder(&aligned)?
            } else {
                let numerator = left.mul(&pow10_big(other.scale - self.scale)?)?;
                numerator.remainder(&right)?
            };
            let signed = if negative && !remainder.is_zero() {
                remainder.negated()
            } else {
                remainder
            };
            return Decimal::from_big(
                signed,
                scale,
                true,
                MAX_PRECISION,
                "the decimal remainder is too large to hold",
            );
        }
        let scale = self.scale.max(other.scale);
        let negative = self.mantissa < 0;
        let left = self.mantissa.unsigned_abs();
        let right = other.mantissa.unsigned_abs();
        let remainder = if self.scale >= other.scale {
            let factor = pow10_wide(self.scale - other.scale)?;
            match right.checked_mul(factor) {
                Some(aligned) => left % aligned,
                // The aligned divisor is past `u128`, and therefore past the
                // dividend too, so the dividend is already the remainder.
                None => left,
            }
        } else {
            let numerator = Wide::product(left, pow10_wide(other.scale - self.scale)?);
            let (_, remainder) = numerator.divide(right);
            remainder
        };
        let mantissa = mantissa_from_magnitude(
            negative,
            remainder,
            "the decimal remainder is too large to hold",
        )?;
        Decimal::new(mantissa, scale)
    }

    /// Adds a whole list exactly, cancelling opposite signs before the `i128`
    /// range is checked.
    ///
    /// Folding [`sum_with`](Self::sum_with) over a list can overflow on an
    /// intermediate even when the exact total fits: two `i128::MAX` values
    /// followed by `-i128::MAX` total `i128::MAX`. This accumulates the aligned
    /// mantissas as signed decimal digits, so only the final value has to fit.
    pub fn sum_all(values: &[Decimal]) -> Result<Decimal, String> {
        let scale = values.iter().map(|value| value.scale).max().unwrap_or(0);
        if values.iter().any(Decimal::uses_wide_precision) {
            let mut total = BigInt::zero();
            for value in values {
                let mut aligned = value.signed_mantissa();
                if value.scale < scale {
                    aligned = aligned.mul(&pow10_big(scale - value.scale)?)?;
                }
                total = total.add(&aligned)?;
            }
            return Decimal::from_big(
                total,
                scale,
                true,
                MAX_PRECISION,
                "the decimal sum is too large to hold",
            );
        }
        let mut total = SignedDigits::zero();
        for value in values {
            total.add(value.mantissa, (scale - value.scale) as usize);
        }
        total.into_decimal(scale)
    }

    /// Orders two decimals exactly.
    ///
    /// The comparison works from the leading digit and scale rather than
    /// aligning both mantissas to a common scale, so it cannot overflow even
    /// when the values span the whole `i128` range.
    pub fn compare(&self, other: Decimal) -> Result<Ordering, String> {
        if self.uses_wide_precision() || other.uses_wide_precision() {
            let (left_negative, left_digits, left_scale) = self.canonical_parts();
            let (right_negative, right_digits, right_scale) = other.canonical_parts();
            if left_digits == "0" && right_digits == "0" {
                return Ok(Ordering::Equal);
            }
            if left_digits == "0" {
                return Ok(if right_negative {
                    Ordering::Greater
                } else {
                    Ordering::Less
                });
            }
            if right_digits == "0" {
                return Ok(if left_negative {
                    Ordering::Less
                } else {
                    Ordering::Greater
                });
            }
            if left_negative != right_negative {
                return Ok(if left_negative {
                    Ordering::Less
                } else {
                    Ordering::Greater
                });
            }
            let ordering = compare_digits(&left_digits, left_scale, &right_digits, right_scale);
            return Ok(if left_negative {
                ordering.reverse()
            } else {
                ordering
            });
        }
        if self.mantissa == 0 && other.mantissa == 0 {
            return Ok(Ordering::Equal);
        }
        if self.mantissa == 0 {
            return Ok(if other.mantissa < 0 {
                Ordering::Greater
            } else {
                Ordering::Less
            });
        }
        if other.mantissa == 0 {
            return Ok(if self.mantissa < 0 {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        let self_negative = self.mantissa < 0;
        let other_negative = other.mantissa < 0;
        if self_negative != other_negative {
            return Ok(if self_negative {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        let ordering = compare_unsigned(
            self.mantissa.unsigned_abs(),
            self.scale,
            other.mantissa.unsigned_abs(),
            other.scale,
        );
        Ok(if self_negative {
            ordering.reverse()
        } else {
            ordering
        })
    }

    /// The absolute value, exact except for the one value an `i128` cannot
    /// make positive: `-2^127`, whose magnitude is one past `i128::MAX`.
    pub fn absolute(&self) -> Result<Decimal, String> {
        if let Some(value) = &self.wide {
            return Ok(Decimal {
                mantissa: 0,
                scale: self.scale,
                wide: Some(value.abs()),
            });
        }
        let mantissa = self
            .mantissa
            .checked_abs()
            .ok_or_else(|| "the decimal is too small to make positive".to_string())?;
        Ok(Decimal {
            mantissa,
            scale: self.scale,
            wide: None,
        })
    }

    /// The greatest whole decimal no greater than this one, exactly.
    ///
    /// A decimal with no fractional part is already whole. Otherwise the
    /// mantissa is divided by its scale, which is exact integer arithmetic:
    /// `floor(-1.2)` is `-2`, not `-1` by truncation.
    pub fn floor(&self) -> Result<Decimal, String> {
        if self.uses_wide_precision() {
            return self.round_to_mode(0, RoundingMode::Floor, false, MAX_PRECISION);
        }
        Ok(self.whole(Whole::Floor))
    }

    /// The least whole decimal no less than this one, exactly.
    pub fn ceil(&self) -> Result<Decimal, String> {
        if self.uses_wide_precision() {
            return self.round_to_mode(0, RoundingMode::Ceil, false, MAX_PRECISION);
        }
        Ok(self.whole(Whole::Ceil))
    }

    /// The nearest whole decimal, with a tie rounded away from zero, exactly.
    ///
    /// This is the same tie rule as `round` on a `number`, and it never leaves
    /// the decimal kind, so money does not become an `f64` on the way.
    pub fn round(&self) -> Result<Decimal, String> {
        if self.uses_wide_precision() {
            return self.round_to_mode(0, RoundingMode::HalfUp, false, MAX_PRECISION);
        }
        Ok(self.whole(Whole::Round))
    }

    fn whole(&self, direction: Whole) -> Decimal {
        if self.scale == 0 {
            return self.clone();
        }
        let divisor = pow10_i128(self.scale);
        let quotient = self.mantissa / divisor;
        let remainder = self.mantissa % divisor;
        let rounded = match direction {
            Whole::Floor if self.mantissa < 0 && remainder != 0 => quotient - 1,
            Whole::Ceil if self.mantissa > 0 && remainder != 0 => quotient + 1,
            Whole::Round if remainder.unsigned_abs() * 2 >= divisor as u128 => {
                if self.mantissa < 0 {
                    quotient - 1
                } else {
                    quotient + 1
                }
            }
            _ => quotient,
        };
        Decimal {
            mantissa: rounded,
            scale: 0,
            wide: None,
        }
    }

    /// The decimal with the opposite sign.
    pub fn negated(&self) -> Result<Decimal, String> {
        if let Some(value) = &self.wide {
            return Ok(Decimal {
                mantissa: 0,
                scale: self.scale,
                wide: Some(value.negated()),
            });
        }
        Ok(Decimal {
            mantissa: self
                .mantissa
                .checked_neg()
                .ok_or_else(|| "the decimal is too large to negate".to_string())?,
            scale: self.scale,
            wide: None,
        })
    }

    /// Whether this decimal is exactly zero.
    pub fn is_zero(&self) -> bool {
        match &self.wide {
            Some(value) => value.is_zero(),
            None => self.mantissa == 0,
        }
    }

    fn normalize(mut mantissa: i128, mut scale: u32) -> Decimal {
        if mantissa == 0 {
            return Decimal::zero();
        }
        while scale > 0 && mantissa % 10 == 0 {
            mantissa /= 10;
            scale -= 1;
        }
        Decimal {
            mantissa,
            scale,
            wide: None,
        }
    }
}

fn compare_unsigned(left: u128, left_scale: u32, right: u128, right_scale: u32) -> Ordering {
    let left_digits = left.to_string();
    let right_digits = right.to_string();
    let left_leading = left_digits.len() as i64 - 1 - i64::from(left_scale);
    let right_leading = right_digits.len() as i64 - 1 - i64::from(right_scale);
    match left_leading.cmp(&right_leading) {
        Ordering::Equal => {
            let width = left_digits.len().max(right_digits.len());
            let left = left_digits.as_bytes();
            let right = right_digits.as_bytes();
            (0..width)
                .map(|index| {
                    left.get(index)
                        .copied()
                        .unwrap_or(b'0')
                        .cmp(&right.get(index).copied().unwrap_or(b'0'))
                })
                .find(|ordering| *ordering != Ordering::Equal)
                .unwrap_or(Ordering::Equal)
        }
        other => other,
    }
}

fn compare_digits(
    left_digits: &str,
    left_scale: u32,
    right_digits: &str,
    right_scale: u32,
) -> Ordering {
    let left_leading = left_digits.len() as i64 - 1 - i64::from(left_scale);
    let right_leading = right_digits.len() as i64 - 1 - i64::from(right_scale);
    match left_leading.cmp(&right_leading) {
        Ordering::Equal => {
            let width = left_digits.len().max(right_digits.len());
            let left = left_digits.as_bytes();
            let right = right_digits.as_bytes();
            (0..width)
                .map(|index| {
                    left.get(index)
                        .copied()
                        .unwrap_or(b'0')
                        .cmp(&right.get(index).copied().unwrap_or(b'0'))
                })
                .find(|ordering| *ordering != Ordering::Equal)
                .unwrap_or(Ordering::Equal)
        }
        other => other,
    }
}

/// The ASCII decimal digits of `magnitude`, written from the end of `buffer`.
fn decimal_digits(mut magnitude: u128, buffer: &mut [u8; 39]) -> &[u8] {
    if magnitude == 0 {
        buffer[38] = b'0';
        return &buffer[38..];
    }
    let mut index = buffer.len();
    while magnitude > 0 {
        index -= 1;
        buffer[index] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
    }
    &buffer[index..]
}

fn pow10_big(power: u32) -> Result<BigInt, String> {
    if power as usize > crate::bigint::MAX_LIMBS * 9 {
        return Err("the decimal needs too many places after the point".to_string());
    }
    let mut text = String::with_capacity(power as usize + 1);
    text.push('1');
    text.extend(std::iter::repeat_n('0', power as usize));
    BigInt::parse(&text)
}

fn pow10_wide(power: u32) -> Result<u128, String> {
    10u128
        .checked_pow(power)
        .ok_or_else(|| "the decimal quotient is too large to hold".to_string())
}

/// `10^power` as an `i128`, for a scale that [`MAX_SCALE`] already bounds.
fn pow10_i128(power: u32) -> i128 {
    10i128.pow(power)
}

/// The direction [`Decimal::whole`] rounds in.
#[derive(Clone, Copy)]
enum Whole {
    Floor,
    Ceil,
    Round,
}

#[derive(Clone, Copy)]
struct Wide([u64; 4]);

impl Wide {
    fn product(left: u128, right: u128) -> Wide {
        let left = [left as u64, (left >> 64) as u64];
        let right = [right as u64, (right >> 64) as u64];
        let mut limbs = [0u64; 4];
        for (i, left_limb) in left.iter().enumerate() {
            let mut carry = 0u128;
            for (j, right_limb) in right.iter().enumerate() {
                let index = i + j;
                let value = u128::from(*left_limb) * u128::from(*right_limb)
                    + u128::from(limbs[index])
                    + carry;
                limbs[index] = value as u64;
                carry = value >> 64;
            }
            let mut index = i + right.len();
            while carry != 0 && index < limbs.len() {
                let value = u128::from(limbs[index]) + carry;
                limbs[index] = value as u64;
                carry = value >> 64;
                index += 1;
            }
        }
        Wide(limbs)
    }

    fn divide(self, divisor: u128) -> (Wide, u128) {
        let mut quotient = [0u64; 4];
        let mut remainder = 0u128;
        for bit in (0..256).rev() {
            remainder = (remainder << 1) | u128::from((self.0[bit / 64] >> (bit % 64)) & 1);
            if remainder >= divisor {
                remainder -= divisor;
                quotient[bit / 64] |= 1u64 << (bit % 64);
            }
        }
        (Wide(quotient), remainder)
    }

    fn divide_small(&mut self, divisor: u64) -> u64 {
        let divisor = u128::from(divisor);
        let mut remainder = 0u128;
        for limb in self.0.iter_mut().rev() {
            let value = (remainder << 64) | u128::from(*limb);
            *limb = (value / divisor) as u64;
            remainder = value % divisor;
        }
        remainder as u64
    }

    fn increment(&mut self) {
        for limb in &mut self.0 {
            let (value, overflow) = limb.overflowing_add(1);
            *limb = value;
            if !overflow {
                return;
            }
        }
    }

    fn to_u128(self) -> Option<u128> {
        if self.0[2] != 0 || self.0[3] != 0 {
            return None;
        }
        Some(u128::from(self.0[0]) | (u128::from(self.0[1]) << 64))
    }
}

/// A signed integer in base ten, least-significant digit first.
///
/// It backs [`Decimal::sum_with`], [`Decimal::difference`] and
/// [`Decimal::sum_all`]: values can cancel to a sum that fits even when an
/// aligned operand or an intermediate partial sum does not, so the accumulator
/// is not limited to an `i128`.
struct SignedDigits {
    negative: bool,
    digits: Vec<u8>,
}

impl SignedDigits {
    fn zero() -> SignedDigits {
        SignedDigits {
            negative: false,
            digits: Vec::new(),
        }
    }

    fn add(&mut self, mantissa: i128, trailing_zeros: usize) {
        self.add_signed(mantissa, trailing_zeros, false);
    }

    fn subtract(&mut self, mantissa: i128, trailing_zeros: usize) {
        self.add_signed(mantissa, trailing_zeros, true);
    }

    fn add_signed(&mut self, mantissa: i128, trailing_zeros: usize, negate: bool) {
        if mantissa == 0 {
            return;
        }
        let negative = (mantissa < 0) != negate;
        let mut magnitude = mantissa.unsigned_abs();
        let mut other = Vec::new();
        while magnitude > 0 {
            other.push((magnitude % 10) as u8);
            magnitude /= 10;
        }
        if trailing_zeros > 0 {
            let mut shifted = vec![0u8; trailing_zeros];
            shifted.extend_from_slice(&other);
            other = shifted;
        }
        if self.digits.is_empty() {
            self.negative = negative;
            self.digits = other;
            return;
        }
        if self.negative == negative {
            self.add_magnitude(&other);
            return;
        }
        match compare_magnitude(&self.digits, &other) {
            Ordering::Greater => self.subtract_magnitude(&other),
            Ordering::Less => {
                self.digits = subtract_magnitude(&other, &self.digits);
                self.negative = negative;
            }
            Ordering::Equal => {
                self.digits.clear();
                self.negative = false;
            }
        }
    }

    fn add_magnitude(&mut self, other: &[u8]) {
        let mut carry = 0u8;
        for index in 0..self.digits.len().max(other.len()) {
            let sum = self.digits.get(index).copied().unwrap_or(0)
                + other.get(index).copied().unwrap_or(0)
                + carry;
            let digit = sum % 10;
            if index < self.digits.len() {
                self.digits[index] = digit;
            } else {
                self.digits.push(digit);
            }
            carry = sum / 10;
        }
        if carry > 0 {
            self.digits.push(carry);
        }
    }

    fn subtract_magnitude(&mut self, other: &[u8]) {
        let mut borrow = 0i8;
        for index in 0..self.digits.len() {
            let mut difference = i8::try_from(self.digits[index]).unwrap()
                - i8::try_from(other.get(index).copied().unwrap_or(0)).unwrap()
                - borrow;
            if difference < 0 {
                difference += 10;
                borrow = 1;
            } else {
                borrow = 0;
            }
            self.digits[index] = difference as u8;
        }
        trim(&mut self.digits);
    }

    fn into_decimal(mut self, mut scale: u32) -> Result<Decimal, String> {
        if self.digits.is_empty() {
            return Ok(Decimal::zero());
        }
        while scale > 0 && self.digits.first() == Some(&0) {
            self.digits.remove(0);
            scale -= 1;
        }
        if self.digits.is_empty() {
            return Ok(Decimal::zero());
        }
        if scale > MAX_SCALE {
            return Err(format!(
                "the decimal sum needs {scale} places after the point; a decimal can have at most {MAX_SCALE}"
            ));
        }
        let mut magnitude = 0u128;
        for digit in self.digits.iter().rev() {
            magnitude = magnitude
                .checked_mul(10)
                .and_then(|value| value.checked_add(u128::from(*digit)))
                .ok_or_else(|| "the decimal sum is too large to hold".to_string())?;
        }
        let mantissa = mantissa_from_magnitude(
            self.negative,
            magnitude,
            "the decimal sum is too large to hold",
        )?;
        Decimal::new(mantissa, scale)
    }
}

fn mantissa_from_magnitude(negative: bool, magnitude: u128, message: &str) -> Result<i128, String> {
    if negative {
        if magnitude == i128::MAX as u128 + 1 {
            Ok(i128::MIN)
        } else if magnitude <= i128::MAX as u128 {
            Ok(-(magnitude as i128))
        } else {
            Err(message.to_string())
        }
    } else if magnitude <= i128::MAX as u128 {
        Ok(magnitude as i128)
    } else {
        Err(message.to_string())
    }
}

fn compare_magnitude(left: &[u8], right: &[u8]) -> Ordering {
    match left.len().cmp(&right.len()) {
        Ordering::Equal => left.iter().rev().cmp(right.iter().rev()),
        other => other,
    }
}

fn subtract_magnitude(larger: &[u8], smaller: &[u8]) -> Vec<u8> {
    let mut difference = larger.to_vec();
    let mut borrow = 0i8;
    for (index, digit) in difference.iter_mut().enumerate() {
        let mut value = i8::try_from(*digit).unwrap()
            - i8::try_from(smaller.get(index).copied().unwrap_or(0)).unwrap()
            - borrow;
        if value < 0 {
            value += 10;
            borrow = 1;
        } else {
            borrow = 0;
        }
        *digit = value as u8;
    }
    trim(&mut difference);
    difference
}

fn trim(digits: &mut Vec<u8>) {
    while digits.last() == Some(&0) {
        digits.pop();
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let negative = self.is_negative();
        let digits = self.magnitude_digits();
        let scale = self.scale as usize;
        if scale == 0 {
            return write!(f, "{}{}", if negative { "-" } else { "" }, digits);
        }
        let (whole, fraction) = if digits.len() <= scale {
            let mut fraction = "0".repeat(scale - digits.len());
            fraction.push_str(&digits);
            ("0".to_string(), fraction)
        } else {
            let split = digits.len() - scale;
            (digits[..split].to_string(), digits[split..].to_string())
        };
        write!(
            f,
            "{}{}.{}",
            if negative { "-" } else { "" },
            whole,
            fraction
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(text: &str) -> Decimal {
        Decimal::parse(text).expect("test decimal should parse")
    }

    #[test]
    fn parsing_normalizes_trailing_zeros() {
        assert_eq!(d("0.10"), d("0.1"));
        assert_eq!(d("+3.1400"), d("3.14"));
        assert_eq!(d("-0.0"), Decimal::zero());
        assert_eq!(d(".5"), d("0.5"));
        assert_eq!(d("5."), d("5"));
        assert_eq!(d("0.0000000000000000010"), d("0.000000000000000001"));
    }

    #[test]
    fn edge_parse_rejects_empty_pointless_and_too_long_text() {
        assert!(Decimal::parse("").is_err());
        assert!(Decimal::parse("-").is_err());
        assert!(Decimal::parse("1.2.3").is_err());
        assert!(Decimal::parse("1e3").is_err());
        assert!(Decimal::parse("0.0000000000000000001").is_err());
    }

    #[test]
    fn edge_negative_minimum_is_representable_as_text_and_quotient() {
        let minimum = Decimal::new(i128::MIN, 0).unwrap();
        assert_eq!(
            d("-170141183460469231731687303715884105728"),
            minimum,
            "negative 2^127 is i128::MIN, not an overflow"
        );
        assert_eq!(
            d("-170141183460469231731687303715884105728")
                .quotient(d("1"))
                .unwrap(),
            minimum,
            "a negative quotient of magnitude 2^127 is i128::MIN"
        );
        assert!(
            Decimal::parse("170141183460469231731687303715884105728").is_err(),
            "positive 2^127 is still one past the i128 range"
        );
    }

    #[test]
    fn addition_is_exact_where_f64_is_not() {
        assert_eq!(d("0.1").sum_with(d("0.2")).unwrap(), d("0.3"));
        assert_ne!(0.1f64 + 0.2, 0.3);
    }

    #[test]
    fn edge_division_rounds_half_away_from_zero_and_refuses_zero() {
        assert_eq!(d("1").quotient(d("3")).unwrap(), d("0.333333333333333333"));
        assert_eq!(d("2").quotient(d("3")).unwrap(), d("0.666666666666666667"));
        assert_eq!(
            d("-2").quotient(d("3")).unwrap(),
            d("-0.666666666666666667")
        );
        assert_eq!(d("1").quotient(d("2")).unwrap(), d("0.5"));
        assert!(d("1").quotient(d("0")).is_err());
    }

    #[test]
    fn edge_division_of_large_representable_quotients_does_not_overflow() {
        assert_eq!(
            d("0.000000000000001001")
                .quotient(d("0.000000000000000001"))
                .unwrap(),
            d("1001")
        );
        assert_eq!(
            d("1000").quotient(d("0.000000000000000001")).unwrap(),
            d("1000000000000000000000")
        );
        assert_eq!(
            d("123456789012345678")
                .quotient(d("0.000000000000000001"))
                .unwrap(),
            d("123456789012345678000000000000000000")
        );
    }

    #[test]
    fn edge_arithmetic_refuses_overflow_and_scale_overflow() {
        let huge = Decimal::parse("170141183460469231731687303715884105727").unwrap();
        assert!(huge.sum_with(huge.clone()).is_err());
        let tiny = d("0.000000000000000001");
        assert!(tiny.product(tiny.clone()).is_err());
    }

    #[test]
    fn edge_remainder_is_exact_and_handles_the_minimum() {
        assert_eq!(d("7").remainder(d("3")).unwrap(), d("1"));
        assert_eq!(d("-7").remainder(d("3")).unwrap(), d("-1"));
        assert_eq!(d("7.5").remainder(d("2")).unwrap(), d("1.5"));
        let minimum = d("-85070591730234615865843651857942052864")
            .product(d("2"))
            .expect("the minimum i128 should be representable");
        assert_eq!(minimum.remainder(d("-1")).unwrap(), Decimal::zero());
        assert!(d("1").remainder(d("0")).is_err());
    }

    #[test]
    fn edge_product_normalizes_before_refusing_the_scale() {
        assert_eq!(
            d("0.0000000025").product(d("0.0000000004")).unwrap(),
            d("0.000000000000000001")
        );
        assert_eq!(
            d("17014118346046923173168730371588410572.5")
                .product(d("2"))
                .unwrap(),
            d("34028236692093846346337460743176821145")
        );
        let tiny = d("0.000000000000000001");
        assert!(tiny.product(tiny.clone()).is_err());
    }

    #[test]
    fn edge_cross_scale_arithmetic_cancels_before_alignment_overflow() {
        let large = d("17014118346046923173168730371588410573");
        let negative = d("-17014118346046923173168730371588410572.7");
        let positive = d("17014118346046923173168730371588410572.7");
        assert_eq!(large.sum_with(negative.clone()).unwrap(), d("0.3"));
        assert_eq!(large.difference(positive).unwrap(), d("0.3"));
        assert_eq!(large.remainder(negative).unwrap(), d("0.3"));
    }

    #[test]
    fn edge_sum_all_cancels_before_checking_the_mantissa_range() {
        let maximum = d("170141183460469231731687303715884105727");
        assert_eq!(
            Decimal::sum_all(&[maximum.clone(), maximum.clone(), maximum.negated().unwrap()])
                .unwrap(),
            maximum
        );
        let tiny = d("0.000000000000000001");
        assert_eq!(
            Decimal::sum_all(&[maximum.clone(), maximum.negated().unwrap(), tiny.clone()]).unwrap(),
            tiny
        );
        assert_eq!(Decimal::sum_all(&[]).unwrap(), Decimal::zero());
        assert!(Decimal::sum_all(&[maximum.clone(), maximum.clone()]).is_err());
    }

    #[test]
    fn display_keeps_the_written_scale() {
        assert_eq!(d("0").to_string(), "0");
        assert_eq!(d("-1.20").to_string(), "-1.2");
        assert_eq!(d("0.001").to_string(), "0.001");
        assert_eq!(d("-0.001").to_string(), "-0.001");
    }

    #[test]
    fn compare_is_exact_across_scales() {
        assert_eq!(d("1.0").compare(d("1")).unwrap(), Ordering::Equal);
        assert_eq!(d("1.01").compare(d("1.1")).unwrap(), Ordering::Less);
        assert_eq!(d("-2").compare(d("-1.999")).unwrap(), Ordering::Less);
    }

    #[test]
    fn edge_compare_does_not_overflow_when_scales_differ_widely() {
        let maximum = d("170141183460469231731687303715884105727");
        let tiny = d("0.000000000000000001");
        assert_eq!(maximum.compare(tiny.clone()).unwrap(), Ordering::Greater);
        assert_eq!(tiny.compare(maximum.clone()).unwrap(), Ordering::Less);
        assert_eq!(
            maximum.negated().unwrap().compare(tiny).unwrap(),
            Ordering::Less
        );
        assert_eq!(
            d("1.000000000000000000").compare(d("1")).unwrap(),
            Ordering::Equal
        );
    }
}
