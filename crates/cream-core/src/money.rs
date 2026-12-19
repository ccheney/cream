use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Add, AddAssign, Mul, Neg, Sub, SubAssign};

/// Exact decimal USD monetary value serialized as a string to preserve precision across JSON/WASM boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Money(#[serde(with = "rust_decimal::serde::str")] pub Decimal);

impl Money {
    pub const ZERO: Self = Self(Decimal::ZERO);

    pub fn from_cents(cents: i64) -> Self {
        Self(Decimal::new(cents, 2))
    }

    pub fn from_decimal(d: Decimal) -> Self {
        Self(d.round_dp(4))
    }

    pub fn round_cents(self) -> Self {
        Self(self.0.round_dp(2))
    }

    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }

    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }

    pub fn is_positive(self) -> bool {
        self.0.is_sign_positive() && !self.0.is_zero()
    }

    pub fn is_negative(self) -> bool {
        self.0.is_sign_negative() && !self.0.is_zero()
    }

    pub fn as_f64(self) -> f64 {
        self.0.to_f64().unwrap_or(0.0)
    }

    pub fn parse(s: &str) -> Result<Self, rust_decimal::Error> {
        Ok(Self(s.parse::<Decimal>()?))
    }

    /// Formats absolute value with thousands separators and 2 decimals, e.g. `$42.06` or `$10,000.00`.
    pub fn format_usd(self) -> String {
        let rounded = self.0.abs().round_dp(2);
        let s = format!("{rounded:.2}");
        let (int_part, frac_part) = s.split_once('.').unwrap_or((&s, "00"));
        let mut with_commas = String::with_capacity(int_part.len() + int_part.len() / 3);
        for (idx, ch) in int_part.chars().rev().enumerate() {
            if idx > 0 && idx % 3 == 0 {
                with_commas.push(',');
            }
            with_commas.push(ch);
        }
        let formatted_int: String = with_commas.chars().rev().collect();
        format!("${formatted_int}.{frac_part}")
    }

    /// Formats signed USD with Unicode minus (`−`) for negatives and `+` for positives.
    pub fn format_signed_usd(self) -> String {
        let rounded = self.0.round_dp(2);
        if rounded.is_sign_negative() && !rounded.is_zero() {
            format!("−{}", self.format_usd())
        } else if rounded.is_sign_positive() && !rounded.is_zero() {
            format!("+{}", self.format_usd())
        } else {
            self.format_usd()
        }
    }

    /// Formats a plain signed USD without `+` for positive values, e.g. `−$221.76` or `$421.40`.
    pub fn format_value_usd(self) -> String {
        let rounded = self.0.round_dp(2);
        if rounded.is_sign_negative() && !rounded.is_zero() {
            format!("−{}", self.format_usd())
        } else {
            self.format_usd()
        }
    }

    /// Formats as plain 2-decimal string without currency symbol, e.g. `"42.08"`.
    pub fn format_plain_2dp(self) -> String {
        format!("{:.2}", self.0.round_dp(2))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_value_usd())
    }
}

impl Add for Money {
    type Output = Self;
    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0 + rhs.0)
    }
}

impl AddAssign for Money {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}

impl Sub for Money {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0 - rhs.0)
    }
}

impl SubAssign for Money {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 -= rhs.0;
    }
}

impl Neg for Money {
    type Output = Self;
    fn neg(self) -> Self::Output {
        Self(-self.0)
    }
}

impl Mul<i64> for Money {
    type Output = Self;
    fn mul(self, rhs: i64) -> Self::Output {
        Self(self.0 * Decimal::from(rhs))
    }
}

impl Mul<Decimal> for Money {
    type Output = Self;
    fn mul(self, rhs: Decimal) -> Self::Output {
        Self(self.0 * rhs)
    }
}

/// Basis points (1 bp = 0.01%). Stored as signed integer for deterministic thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Bps(pub i64);

impl Bps {
    pub fn format_pct(self) -> String {
        let sign = if self.0 > 0 {
            "+"
        } else if self.0 < 0 {
            "−"
        } else {
            ""
        };
        let abs = self.0.unsigned_abs();
        format!("{sign}{}.{:02}%", abs / 100, abs % 100)
    }

    pub fn format_pct_1dp(self) -> String {
        let sign = if self.0 > 0 {
            "+"
        } else if self.0 < 0 {
            "−"
        } else {
            ""
        };
        let rounded_tenths = (self.0.unsigned_abs() + 5) / 10;
        format!("{sign}{}.{}%", rounded_tenths / 10, rounded_tenths % 10)
    }
}
