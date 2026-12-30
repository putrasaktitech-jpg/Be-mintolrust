use shared::{AppError, AppResult, Rupiah};

pub const APP_FEE_TIER_THRESHOLD_RP: i64 = 1_000_000;
pub const APP_FEE_TIER1_BPS: i64 = 1_000; // 10%
pub const APP_FEE_TIER2_BPS: i64 = 500; // 5%
pub const APP_FEE_MIN_RP: i64 = 5_000;
pub const PARTNER_COMMISSION_BPS: i64 = 800; // 8%
pub const WARRANTY_RESERVE_RP: i64 = 1_000;
/// Biaya DOKU terburuk per transaksi: VA BCA Rp4.500 + PPN 11%. Sesuaikan dengan kontrak DOKU.
pub const DOKU_MIN_COST_RP: i64 = 4_995;
/// QRIS 0,7% + PPN 11%, dibulatkan ke atas.
pub const DOKU_QRIS_COST_BPS: i64 = 78;

/// Cadangan biaya DOKU untuk sebuah tagihan, diambil dari kanal termahal yang ditawarkan.
pub fn doku_cost_reserve(total: Rupiah) -> AppResult<Rupiah> {
    Ok(total
        .checked_bps(DOKU_QRIS_COST_BPS)?
        .max(Rupiah(DOKU_MIN_COST_RP)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuoteBreakdown {
    pub subtotal: Rupiah,
    pub app_fee: Rupiah,
    pub partner_commission: Rupiah,
    pub mitra_share: Rupiah,
    pub promo_discount: Rupiah,
    pub locked_total: Rupiah,
    pub warranty_reserve: Rupiah,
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

/// Menghitung App Fee berjenjang:
/// 10% untuk subtotal s/d Rp1.000.000, 5% untuk kelebihan di atas Rp1.000.000, minimal Rp5.000.
pub fn calculate_app_fee(subtotal: Rupiah) -> AppResult<Rupiah> {
    if subtotal.as_i64() <= 0 {
        return Err(AppError::Validation(
            "Subtotal layanan harus lebih besar dari Rp0.".to_owned(),
        ));
    }

    let sub = subtotal.as_i64();
    let tier1_base = Rupiah(sub.min(APP_FEE_TIER_THRESHOLD_RP));
    let tier1_fee = tier1_base.checked_bps(APP_FEE_TIER1_BPS)?;

    let tier2_fee = if sub > APP_FEE_TIER_THRESHOLD_RP {
        Rupiah(sub - APP_FEE_TIER_THRESHOLD_RP).checked_bps(APP_FEE_TIER2_BPS)?
    } else {
        Rupiah::ZERO
    };

    let combined = tier1_fee.checked_add(tier2_fee)?;
    Ok(Rupiah(combined.as_i64().max(APP_FEE_MIN_RP)))
}

/// Menghitung komisi mitra sebesar 8% (`800 bps`) dari subtotal jasa awal.
pub fn calculate_partner_commission(subtotal: Rupiah) -> AppResult<Rupiah> {
    if subtotal.as_i64() <= 0 {
        return Err(AppError::Validation(
            "Subtotal layanan harus lebih besar dari Rp0.".to_owned(),
        ));
    }
    subtotal.checked_bps(PARTNER_COMMISSION_BPS)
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
    let warranty_reserve = Rupiah(WARRANTY_RESERVE_RP);

    Ok(QuoteBreakdown {
        subtotal,
        app_fee,
        partner_commission,
        mitra_share,
        promo_discount,
        locked_total,
        warranty_reserve,
    })
}

/// Menghitung potongan promo dan memverifikasi *Zero-Loss Guardrail*
/// (anggaran bulanan tidak jebol dan margin setelah cadangan garansi & biaya DOKU tetap >= `min_net_margin_rp`).
pub fn evaluate_promo_with_guardrail(
    subtotal: Rupiah,
    app_fee: Rupiah,
    partner_commission: Rupiah,
    rule: &PromoRule,
) -> AppResult<Rupiah> {
    let raw_discount = match rule.kind {
        PromoKind::FixedRp => Rupiah(rule.value),
        PromoKind::PercentBps => subtotal.checked_bps(rule.value)?,
    };

    let capped_by_rule = if rule.max_discount_rp > 0 {
        raw_discount.as_i64().min(rule.max_discount_rp)
    } else {
        raw_discount.as_i64()
    };

    let gross_customer = subtotal.checked_add(app_fee)?;
    let discount = Rupiah(capped_by_rule.min(gross_customer.as_i64()).max(0));

    let remaining_budget = rule
        .monthly_budget_rp
        .checked_sub(rule.budget_used_rp)
        .ok_or(AppError::ArithmeticOverflow)?;
    if discount.as_i64() > remaining_budget {
        return Err(AppError::Conflict(
            "Kuota anggaran promo bulan ini sudah habis.".to_owned(),
        ));
    }

    let platform_gross = app_fee.checked_add(partner_commission)?;
    let after_discount = platform_gross.checked_sub(discount)?;
    let net_margin = after_discount
        .checked_sub(Rupiah(WARRANTY_RESERVE_RP))?
        .checked_sub(doku_cost_reserve(gross_customer)?)?;

    if net_margin.as_i64() < rule.min_net_margin_rp {
        return Err(AppError::Conflict(
            "Kode promo tidak dapat dipakai untuk nominal pesanan ini.".to_owned(),
        ));
    }

    Ok(discount)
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

    #[test]
    fn zero_loss_guardrail_rejects_excessive_promo_discount() {
        let subtotal = Rupiah(100_000);
        let app_fee = Rupiah(10_000);
        let commission = Rupiah(8_000); // platform gross = 18.000, after warranty 1.000 = 17.000

        // Diskon 20.000 melanggar min_net_margin_rp = 2.000 -> ditolak!
        let bad_rule = PromoRule {
            kind: PromoKind::FixedRp,
            value: 20_000,
            max_discount_rp: 20_000,
            monthly_budget_rp: 1_000_000,
            budget_used_rp: 0,
            min_net_margin_rp: 2_000,
        };
        assert!(evaluate_promo_with_guardrail(subtotal, app_fee, commission, &bad_rule).is_err());

        // Diskon 10.000 -> net margin 18.000 - 10.000 - 1.000 - 4.995 = 2.005 >= 2.000 -> lolos!
        let ok_rule = PromoRule {
            kind: PromoKind::FixedRp,
            value: 10_000,
            max_discount_rp: 10_000,
            monthly_budget_rp: 1_000_000,
            budget_used_rp: 0,
            min_net_margin_rp: 2_000,
        };
        assert_eq!(
            evaluate_promo_with_guardrail(subtotal, app_fee, commission, &ok_rule).unwrap(),
            Rupiah(10_000)
        );
    }
}
