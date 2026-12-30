-- Pengaman uang untuk production: invoice DOKU Checkout, refund, pencairan anti-dobel, kompensasi keselamatan.

-- 1. Invoice: tautan DOKU Checkout, nominal yang benar-benar diterima, dan jejak polling status.
ALTER TABLE ledger_payments.payment_invoices
    ADD COLUMN checkout_url TEXT,
    ADD COLUMN paid_amount_rp BIGINT CHECK (paid_amount_rp >= 0),
    ADD COLUMN last_inquired_at TIMESTAMPTZ;

UPDATE ledger_payments.payment_invoices SET paid_amount_rp = amount_rp WHERE status = 'PAID';

-- Hanya 1 tagihan aktif per order per tujuan (tip boleh lebih dari satu).
UPDATE ledger_payments.payment_invoices i
SET status = 'EXPIRED', updated_at = NOW()
WHERE i.status = 'PENDING'
  AND i.purpose <> 'TIP'
  AND EXISTS (
      SELECT 1 FROM ledger_payments.payment_invoices newer
      WHERE newer.order_id = i.order_id
        AND newer.purpose = i.purpose
        AND newer.status = 'PENDING'
        AND (newer.created_at, newer.id) > (i.created_at, i.id)
  );

CREATE UNIQUE INDEX uq_payment_invoices_one_pending
    ON ledger_payments.payment_invoices(order_id, purpose)
    WHERE status = 'PENDING' AND purpose <> 'TIP';

CREATE INDEX idx_payment_invoices_poll
    ON ledger_payments.payment_invoices(status, last_inquired_at)
    WHERE status IN ('PENDING', 'EXPIRED');

-- 2. Uang yang harus dikembalikan ke pelanggan (bayar dobel, nominal beda, refund oleh admin).
CREATE TABLE ledger_payments.refunds (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id      UUID NOT NULL,
    invoice_id    UUID UNIQUE REFERENCES ledger_payments.payment_invoices(id) ON DELETE RESTRICT,
    amount_rp     BIGINT NOT NULL CHECK (amount_rp > 0),
    reason        TEXT NOT NULL,
    status        TEXT NOT NULL DEFAULT 'OPEN' CHECK (status IN ('OPEN', 'PAID')),
    transfer_ref  TEXT,
    created_by    UUID,
    completed_by  UUID,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at  TIMESTAMPTZ,
    CHECK (status = 'OPEN' OR (transfer_ref IS NOT NULL AND completed_at IS NOT NULL))
);

CREATE INDEX idx_refunds_status ON ledger_payments.refunds(status, created_at);
CREATE INDEX idx_refunds_order ON ledger_payments.refunds(order_id);

-- 3. Pencairan: `SENT` = sudah/mungkin sudah dikirim ke DOKU dan hasilnya belum pasti.
ALTER TABLE ledger_payments.payout_items
    ADD COLUMN failure_reason TEXT,
    ADD COLUMN sent_at TIMESTAMPTZ,
    ADD COLUMN last_inquired_at TIMESTAMPTZ,
    ADD COLUMN bank_account_number TEXT,
    ADD COLUMN fee_rp BIGINT CHECK (fee_rp >= 0);

UPDATE ledger_payments.payout_items i
SET status = 'FAILED', failure_reason = 'duplikat sebelum migrasi 0010', updated_at = NOW()
WHERE i.status = 'PENDING'
  AND EXISTS (
      SELECT 1 FROM ledger_payments.payout_items newer
      WHERE newer.mitra_id = i.mitra_id
        AND newer.status IN ('PENDING', 'SENT')
        AND (newer.created_at, newer.id) > (i.created_at, i.id)
  );

CREATE UNIQUE INDEX uq_payout_items_one_active_per_mitra
    ON ledger_payments.payout_items(mitra_id)
    WHERE status IN ('PENDING', 'SENT');

ALTER TABLE ledger_payments.payout_batches ADD CHECK (period_start <= period_end) NOT VALID;

INSERT INTO ledger_payments.ledger_accounts (code, owner_id, account_type) VALUES
    ('EXPENSE:PROMO_SUBSIDY', NULL, 'EXPENSE'),
    ('EXPENSE:SAFETY_COMPENSATION', NULL, 'EXPENSE'),
    ('EXPENSE:CUSTOMER_REFUND', NULL, 'EXPENSE'),
    ('EXPENSE:PAYMENT_GATEWAY_FEE', NULL, 'EXPENSE')
ON CONFLICT (code) DO NOTHING;

-- 4. Order: persetujuan kompensasi keselamatan & pembatasan tebakan kode mulai.
ALTER TABLE orders_dispatch.orders
    ADD COLUMN safety_compensation_status TEXT NOT NULL DEFAULT 'NONE'
        CHECK (safety_compensation_status IN ('NONE', 'REVIEW', 'APPROVED', 'POSTED', 'REJECTED')),
    ADD COLUMN start_code_failed_attempts INT NOT NULL DEFAULT 0,
    ADD COLUMN start_code_locked_until TIMESTAMPTZ;

UPDATE orders_dispatch.orders
SET safety_compensation_status = 'REVIEW'
WHERE safety_compensation_rp > 0;

CREATE INDEX idx_orders_safety_compensation ON orders_dispatch.orders(safety_compensation_status)
    WHERE safety_compensation_status IN ('REVIEW', 'APPROVED');
