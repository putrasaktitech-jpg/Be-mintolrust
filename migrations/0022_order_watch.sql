-- Penjaga pesanan berjalan: pengingat, pesanan macet, dan mitra pengganti otomatis.

ALTER TABLE orders_dispatch.orders
    ADD COLUMN payment_reminders INT NOT NULL DEFAULT 0 CHECK (payment_reminders >= 0),
    ADD COLUMN payment_overdue_at TIMESTAMPTZ,
    ADD COLUMN visit_eve_reminded_at TIMESTAMPTZ,
    ADD COLUMN depart_reminded_at TIMESTAMPTZ,
    -- Status saat pesanan dinyatakan macet; tidak berlaku lagi begitu statusnya berubah.
    ADD COLUMN stuck_status TEXT,
    ADD COLUMN stuck_escalated_at TIMESTAMPTZ,
    ADD COLUMN auto_reassign_count INT NOT NULL DEFAULT 0 CHECK (auto_reassign_count >= 0),
    -- Tenggat berangkat baru berjalan setelah uang pelanggan tertahan.
    ADD COLUMN wallet_held_at TIMESTAMPTZ;

CREATE INDEX idx_orders_running ON orders_dispatch.orders(status)
    WHERE status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS', 'AWAITING_PAYMENT');
