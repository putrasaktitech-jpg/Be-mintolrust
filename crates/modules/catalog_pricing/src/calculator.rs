use shared::{AppError, AppResult, Rupiah};

pub const APP_FEE_TIER_THRESHOLD_RP: i64 = 1_000_000;
pub const APP_FEE_TIER1_BPS: i64 = 1_000; // 10%
pub const APP_FEE_TIER2_BPS: i64 = 500; // 5%
pub const APP_FEE_MIN_RP: i64 = 5_000;
pub const APP_FEE_ROUND_TO_RP: i64 = 1_000;
/// Harga jasa paling kecil per kunjungan.
pub const MIN_ORDER_SUBTOTAL_RP: i64 = 50_000;
/// Sisa bersih minimal per pesanan setelah potongan promo dan biaya DOKU.
pub const PROMO_MIN_NET_MARGIN_RP: i64 = 3_000;
pub const PARTNER_COMMISSION_BPS: i64 = 800; // 8%
/// Perkiraan biaya DOKU selama metode bayar belum dipilih: VA BCA Rp4.500 + PPN 11%.
/// Sesuaikan dengan kontrak DOKU.
pub const DOKU_COST_RP: i64 = 4_995;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuoteBreakdown {
    pub subtotal: Rupiah,
    pub app_fee: Rupiah,
    pub partner_commission: Rupiah,
    pub mitra_share: Rupiah,
    pub promo_discount: Rupiah,
    pub locked_total: Rupiah,
}

#[derive(Debug, Clone, Copy)]
pub struct PromoRule {
    pub kind: PromoKind,
    pub value: i64,
    pub max_discount_rp: i64,
    pub monthly_budget_rp: i64,
    pub budget_used_rp: i64,
    pub min_net_margin_rp: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromoKind {
    FixedRp,
    PercentBps,
}

impl PromoKind {
    pub(crate) fn parse(raw: &str) -> AppResult<Self> {
        match raw {
            "FIXED_RP" => Ok(Self::FixedRp),
            "PERCENT_BPS" => Ok(Self::PercentBps),
            _ => Err(AppError::Internal(
                "Tipe promo di database tidak dikenali.".to_owned(),
            )),
        }
    }
}

/// Menghitung App Fee berjenjang:
/// 10% untuk subtotal s/d Rp1.000.000, 5% untuk kelebihan di atas Rp1.000.000, minimal Rp5.000.
pub fn calculate_app_fee(subtotal: Rupiah) -> AppResult<Rupiah> {
    if subtotal.as_i64() <= 0 {
        return Err(AppError::Validation(
            "Subtotal layanan harus lebih besar dari Rp0.".to_owned(),
        ));
    }

    let sub = subtotal.as_i64();
    // Dijumlah dalam 1/10.000 rupiah dan dibulatkan sekali, supaya hasilnya tidak bergantung
    // pada pembulatan tiap jenjang.
    let base = i128::from(sub.min(APP_FEE_TIER_THRESHOLD_RP));
    let above = i128::from(sub) - base;
    let raw = base * i128::from(APP_FEE_TIER1_BPS) + above * i128::from(APP_FEE_TIER2_BPS);
    let step = i128::from(APP_FEE_ROUND_TO_RP) * 10_000;
    let rounded = (raw + step / 2) / step * i128::from(APP_FEE_ROUND_TO_RP);
    let fee = i64::try_from(rounded).map_err(|_| AppError::ArithmeticOverflow)?;
    Ok(Rupiah(fee.max(APP_FEE_MIN_RP)))
}

/// Menghitung komisi mitra sebesar 8% (`800 bps`) dari subtotal jasa awal.
pub fn calculate_partner_commission(subtotal: Rupiah) -> AppResult<Rupiah> {
    if subtotal.as_i64() <= 0 {
        return Err(AppError::Validation(
            "Subtotal layanan harus lebih besar dari Rp0.".to_owned(),
        ));
    }
    subtotal.checked_bps_rounded(PARTNER_COMMISSION_BPS)
}

/// Menghitung rincian harga lengkap untuk pelanggan & hak mitra.
pub fn calculate_quote_breakdown(
    subtotal: Rupiah,
    promo_discount: Rupiah,
) -> AppResult<QuoteBreakdown> {
    if promo_discount.as_i64() < 0 {
        return Err(AppError::Validation(
            "Diskon promo tidak boleh bernilai negatif.".to_owned(),
        ));
    }

    let app_fee = calculate_app_fee(subtotal)?;
    let partner_commission = calculate_partner_commission(subtotal)?;
    let mitra_share = subtotal.checked_sub(partner_commission)?;
    let gross_customer = subtotal.checked_add(app_fee)?;

    if promo_discount > gross_customer {
        return Err(AppError::Validation(
            "Nominal diskon melebihi total tagihan.".to_owned(),
        ));
    }

    let locked_total = gross_customer.checked_sub(promo_discount)?;
    Ok(QuoteBreakdown {
        subtotal,
        app_fee,
        partner_commission,
        mitra_share,
        promo_discount,
        locked_total,
    })
}

/// Menghitung potongan promo yang benar-benar berlaku. Potongan hanya boleh memakan biaya layanan,
/// tidak pernah upah mitra, dan dikecilkan bila sisa bersih Mintol setelah biaya DOKU akan turun di
/// bawah batas minimal atau bila anggaran bulan ini tidak cukup.
pub fn evaluate_promo_with_guardrail(
    subtotal: Rupiah,
    app_fee: Rupiah,
    partner_commission: Rupiah,
    rule: &PromoRule,
) -> AppResult<Rupiah> {
    let capped = promo_raw_discount(subtotal, rule.kind, rule.value, rule.max_discount_rp)?;

    let floor = promo_fee_floor(partner_commission, rule.min_net_margin_rp)?;
    let room = app_fee.checked_sub(floor)?.as_i64();
    if room <= 0 {
        return Err(AppError::Conflict(
            "Promo ini tidak berlaku untuk pesanan ini.".to_owned(),
        ));
    }

    let remaining_budget = rule
        .monthly_budget_rp
        .checked_sub(rule.budget_used_rp)
        .ok_or(AppError::ArithmeticOverflow)?;
    let discount = capped.min(room).min(remaining_budget);
    if discount <= 0 {
        return Err(AppError::Conflict(
            "Promo bulan ini sudah habis. Coba lagi bulan depan.".to_owned(),
        ));
    }
    Ok(Rupiah(discount))
}

/// Potongan menurut syarat promo saja; `max_discount_rp` 0 berarti tanpa batas.
pub(crate) fn promo_raw_discount(
    subtotal: Rupiah,
    kind: PromoKind,
    value: i64,
    max_discount_rp: i64,
) -> AppResult<i64> {
    let raw = match kind {
        PromoKind::FixedRp => value,
        PromoKind::PercentBps => subtotal.checked_bps(value)?.as_i64(),
    };
    Ok(if max_discount_rp > 0 {
        raw.min(max_discount_rp)
    } else {
        raw
    })
}

/// Bagian biaya layanan yang masih boleh dijadikan potongan, bisa 0.
pub fn discount_room(app_fee: Rupiah, partner_commission: Rupiah) -> AppResult<i64> {
    let floor = promo_fee_floor(partner_commission, PROMO_MIN_NET_MARGIN_RP)?;
    Ok(app_fee.checked_sub(floor)?.as_i64().max(0))
}

/// Biaya layanan terkecil setelah potongan, dibulatkan ke atas ke kelipatan `APP_FEE_ROUND_TO_RP`.
pub(crate) fn promo_fee_floor(
    partner_commission: Rupiah,
    min_net_margin_rp: i64,
) -> AppResult<Rupiah> {
    let needed = Rupiah(DOKU_COST_RP)
        .checked_add(Rupiah(min_net_margin_rp.max(PROMO_MIN_NET_MARGIN_RP)))?
        .checked_sub(partner_commission)?
        .as_i64()
        .max(0);
    let steps = needed / APP_FEE_ROUND_TO_RP + i64::from(needed % APP_FEE_ROUND_TO_RP > 0);
    steps
        .checked_mul(APP_FEE_ROUND_TO_RP)
        .map(Rupiah)
        .ok_or(AppError::ArithmeticOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_fee_tiers_and_minimum_work() {
        // Rp100.000 -> 10% = Rp10.000; komisi 8% = Rp8.000; mitra = Rp92.000; total = Rp110.000
        let q = calculate_quote_breakdown(Rupiah(100_000), Rupiah::ZERO).unwrap();
        assert_eq!(q.app_fee, Rupiah(10_000));
        assert_eq!(q.partner_commission, Rupiah(8_000));
        assert_eq!(q.mitra_share, Rupiah(92_000));
        assert_eq!(q.locked_total, Rupiah(110_000));

        // Subtotal kecil Rp30.000 -> 10% = Rp3.000, naik ke minimum Rp5.000
        assert_eq!(calculate_app_fee(Rupiah(30_000)).unwrap(), Rupiah(5_000));

        // Subtotal besar Rp1.500.000 -> 10% dari 1jt (100rb) + 5% dari 500rb (25rb) = Rp125.000
        assert_eq!(
            calculate_app_fee(Rupiah(1_500_000)).unwrap(),
            Rupiah(125_000)
        );
    }

    // Angka di tes-tes ini dihitung dengan `src/pricing/app-fee.ts` dan `promo-rules.ts` krayo-api.
    #[test]
    fn app_fee_and_commission_match_krayo_api() {
        for (subtotal, fee, commission) in [
            (50_000, 5_000, 4_000),
            (54_999, 5_000, 4_400),
            (55_000, 6_000, 4_400),
            (75_000, 8_000, 6_000),
            (84_999, 8_000, 6_800),
            (94_999, 9_000, 7_600),
            (225_000, 23_000, 18_000),
            (1_009_999, 100_000, 80_800),
            (1_010_000, 101_000, 80_800),
            (1_333_333, 117_000, 106_667),
        ] {
            assert_eq!(calculate_app_fee(Rupiah(subtotal)).unwrap(), Rupiah(fee));
            assert_eq!(
                calculate_partner_commission(Rupiah(subtotal)).unwrap(),
                Rupiah(commission)
            );
        }
        // Contoh di docs/EKONOMI-MINTOL-2026-12.md: bayar Rp83.000, mitra Rp69.000.
        let q = calculate_quote_breakdown(Rupiah(75_000), Rupiah::ZERO).unwrap();
        assert_eq!(q.locked_total, Rupiah(83_000));
        assert_eq!(q.mitra_share, Rupiah(69_000));
    }

    #[test]
    fn promo_is_trimmed_so_the_platform_keeps_its_margin() {
        let discount = |subtotal: i64, value: i64, budget_used_rp: i64, margin: i64| {
            let q = calculate_quote_breakdown(Rupiah(subtotal), Rupiah::ZERO).unwrap();
            evaluate_promo_with_guardrail(
                q.subtotal,
                q.app_fee,
                q.partner_commission,
                &PromoRule {
                    kind: PromoKind::FixedRp,
                    value,
                    max_discount_rp: value,
                    monthly_budget_rp: 1_000_000,
                    budget_used_rp,
                    min_net_margin_rp: margin,
                },
            )
            .map(|d| d.as_i64())
        };
        // 100.000: komisi 8.000 sudah menutup 4.995 + 3.000, jadi seluruh biaya layanan boleh habis.
        assert_eq!(discount(100_000, 20_000, 0, 0).unwrap(), 10_000);
        assert_eq!(discount(100_000, 7_000, 0, 0).unwrap(), 7_000);
        // 75.000: butuh 1.995 lagi -> biaya layanan tidak turun di bawah 2.000.
        assert_eq!(discount(75_000, 20_000, 0, 0).unwrap(), 6_000);
        assert_eq!(discount(50_000, 20_000, 0, 0).unwrap(), 1_000);
        // Batas per promo boleh lebih ketat, tidak boleh lebih longgar.
        assert_eq!(discount(100_000, 20_000, 0, 5_000).unwrap(), 8_000);
        assert!(discount(50_000, 20_000, 0, 5_000).is_err());
        // Sisa anggaran.
        assert_eq!(discount(100_000, 10_000, 996_000, 0).unwrap(), 4_000);
        assert!(discount(100_000, 10_000, 1_000_000, 0).is_err());
    }
}
