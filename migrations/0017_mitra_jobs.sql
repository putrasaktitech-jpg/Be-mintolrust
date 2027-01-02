-- Alur kerja mitra: bukti kedatangan, foto pelanggan tidak ada, dan kompensasi keselamatan yang
-- diambil dari dana tertahan pelanggan.
ALTER TABLE orders_dispatch.orders
    ADD COLUMN gps_anomaly_count INT NOT NULL DEFAULT 0,
    ADD COLUMN arrived_lat DOUBLE PRECISION,
    ADD COLUMN arrived_lng DOUBLE PRECISION,
    ADD COLUMN arrived_distance_m INT,
    ADD COLUMN no_show_media_id UUID,
    DROP CONSTRAINT orders_safety_compensation_status_check,
    -- HOLD = menunggu diambil dari dana DOKU Wallet pelanggan yang tertahan.
    ADD CONSTRAINT orders_safety_compensation_status_check
        CHECK (safety_compensation_status IN ('NONE', 'HOLD', 'REVIEW', 'APPROVED', 'POSTED', 'REJECTED'));

ALTER TABLE ledger_payments.payment_invoices
    DROP CONSTRAINT payment_invoices_purpose_check,
    ADD CONSTRAINT payment_invoices_purpose_check
        CHECK (purpose IN ('ORDER_PAYMENT', 'TIP', 'CANCELLATION_FEE', 'SAFETY_COMPENSATION'));

-- Satu mitra menandai pelanggan paling banyak sekali per pesanan.
CREATE UNIQUE INDEX idx_customer_flags_once
    ON orders_dispatch.customer_flags(order_id, mitra_id);

ALTER TABLE partner.mitras
    ADD COLUMN suspend_reason TEXT,
    ADD COLUMN retrained_at TIMESTAMPTZ;
