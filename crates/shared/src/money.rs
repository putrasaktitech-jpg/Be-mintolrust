use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::AppError;

/// Nilai uang dalam satuan penuh Rupiah (tanpa floating-point `f64`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    ToSchema,
)]
#[serde(transparent)]
pub struct Rupiah(pub i64);

impl Rupiah {
    pub const ZERO: Self = Self(0);

    #[must_use]
    pub const fn from_i64(amount: i64) -> Self {
        Self(amount)
    }

    #[must_use]
    pub const fn as_i64(self) -> i64 {
        self.0
    }

    #[must_use]
    pub const fn is_non_negative(self) -> bool {
        self.0 >= 0
    }

    /// Menjumlahkan nominal secara aman (mencegah integer overflow).
    pub fn checked_add(self, rhs: Self) -> Result<Self, AppError> {
        self.0
            .checked_add(rhs.0)
            .map(Self)
            .ok_or(AppError::ArithmeticOverflow)
    }

    /// Mengurangkan nominal secara aman (mencegah integer overflow).
    pub fn checked_sub(self, rhs: Self) -> Result<Self, AppError> {
        self.0
            .checked_sub(rhs.0)
            .map(Self)
            .ok_or(AppError::ArithmeticOverflow)
    }

    /// Menghitung persentase dalam basis poin (`10_000` bps = 100%, `800` bps = 8%)
    /// menggunakan aritmatika integer (`i128`) dengan pembulatan ke bawah.
    pub fn checked_bps(self, basis_points: i64) -> Result<Self, AppError> {
        if basis_points < 0 {
            return Err(AppError::Validation(
                "Persentase tarif tidak boleh bernilai negatif.".to_owned(),
            ));
        }
        let numerator = i128::from(self.0)
            .checked_mul(i128::from(basis_points))
            .ok_or(AppError::ArithmeticOverflow)?;
        let value = numerator / 10_000;
        let result = i64::try_from(value).map_err(|_| AppError::ArithmeticOverflow)?;
        Ok(Self(result))
    }

    /// Seperti [`Self::checked_bps`], tetapi dibulatkan ke rupiah terdekat (0,5 ke atas).
    pub fn checked_bps_rounded(self, basis_points: i64) -> Result<Self, AppError> {
        if basis_points < 0 || self.0 < 0 {
            return Err(AppError::Validation(
                "Nominal dan persentase tarif tidak boleh bernilai negatif.".to_owned(),
            ));
        }
        let value = (i128::from(self.0) * i128::from(basis_points) + 5_000) / 10_000;
        i64::try_from(value)
            .map(Self)
            .map_err(|_| AppError::ArithmeticOverflow)
    }
}

/// `125000` tampil sebagai `Rp125.000`.
impl fmt::Display for Rupiah {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0 < 0 { "-Rp" } else { "Rp" })?;
        let digits = self.0.unsigned_abs().to_string();
        for (i, digit) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                f.write_str(".")?;
            }
            write!(f, "{digit}")?;
        }
        Ok(())
    }
}

/// Ditulis seperti di aplikasi: "Rp 2.500".
#[must_use]
pub fn rupiah(amount: i64) -> String {
    let digits = amount.unsigned_abs().to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push('.');
        }
        text.push(digit);
    }
    format!("{}Rp {text}", if amount < 0 { "-" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_shown_with_thousands_separators() {
        assert_eq!(Rupiah(0).to_string(), "Rp0");
        assert_eq!(Rupiah(950).to_string(), "Rp950");
        assert_eq!(Rupiah(1_250_000).to_string(), "Rp1.250.000");
        assert_eq!(Rupiah(-15_000).to_string(), "-Rp15.000");
    }

    #[test]
    fn rupiah_text_groups_thousands() {
        assert_eq!(rupiah(0), "Rp 0");
        assert_eq!(rupiah(999), "Rp 999");
        assert_eq!(rupiah(2_500), "Rp 2.500");
        assert_eq!(rupiah(-1_250_000), "-Rp 1.250.000");
    }

    #[test]
    fn rupiah_checked_operations_work() {
        let base = Rupiah::from_i64(100_000);
        let fee = Rupiah::from_i64(10_000);
        assert_eq!(base.checked_add(fee).unwrap(), Rupiah(110_000));
        assert_eq!(base.checked_sub(fee).unwrap(), Rupiah(90_000));
    }

    #[test]
    fn rupiah_bps_calculates_exact_integer_percentages() {
        let service_price = Rupiah(100_000);
        // 10% app fee = 1000 bps -> Rp10.000
        assert_eq!(service_price.checked_bps(1_000).unwrap(), Rupiah(10_000));
        // 8% partner commission = 800 bps -> Rp8.000
        assert_eq!(service_price.checked_bps(800).unwrap(), Rupiah(8_000));
        // 5% extras fee = 500 bps -> Rp5.000
        assert_eq!(service_price.checked_bps(500).unwrap(), Rupiah(5_000));
    }

    #[test]
    fn rupiah_overflow_returns_error() {
        let max = Rupiah(i64::MAX);
        assert!(matches!(
            max.checked_add(Rupiah(1)),
            Err(AppError::ArithmeticOverflow)
        ));
    }
}
