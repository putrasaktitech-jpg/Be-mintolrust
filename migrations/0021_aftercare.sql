-- Garansi, laporan kerusakan, bantuan, dan laporan "yang datang orang lain".

ALTER TABLE orders_dispatch.warranty_claims
    ADD COLUMN photo_media_ids UUID[] NOT NULL DEFAULT '{}',
    ADD COLUMN resolve_photo_media_ids UUID[] NOT NULL DEFAULT '{}',
    ADD COLUMN escalated_at TIMESTAMPTZ;

CREATE INDEX idx_warranty_claims_mitra ON orders_dispatch.warranty_claims(mitra_id, status);

-- Jasa tanpa garansi tidak punya batas garansi.
UPDATE orders_dispatch.orders SET warranty_until = NULL WHERE warranty_until <= paid_at;

-- Belum pernah dipakai; laporan kerusakan selalu dibaca bersama pesanannya.
ALTER TABLE trust_ops.damage_reports SET SCHEMA orders_dispatch;
ALTER TABLE orders_dispatch.damage_reports
    DROP CONSTRAINT damage_reports_status_check,
    DROP COLUMN photo_r2_keys,
    DROP COLUMN claim_rp,
    ADD COLUMN mitra_id UUID NOT NULL,
    ADD COLUMN photo_media_ids UUID[] NOT NULL DEFAULT '{}',
    ADD COLUMN partner_response TEXT,
    ADD COLUMN responded_at TIMESTAMPTZ,
    ADD COLUMN escalated_by TEXT CHECK (escalated_by IN ('customer', 'timeout')),
    ADD COLUMN escalated_at TIMESTAMPTZ,
    ADD COLUMN resolved_at TIMESTAMPTZ,
    ADD COLUMN rejected_at TIMESTAMPTZ,
    ADD COLUMN compensation_rp BIGINT NOT NULL DEFAULT 0
        CHECK (compensation_rp BETWEEN 0 AND 1000000),
    ADD COLUMN decision_note TEXT;
ALTER TABLE orders_dispatch.damage_reports
    ADD CONSTRAINT damage_reports_status_check
        CHECK (status IN ('OPEN', 'ACCEPTED', 'DISPUTED', 'ESCALATED', 'RESOLVED')),
    ADD CONSTRAINT damage_reports_order_id_fkey
        FOREIGN KEY (order_id) REFERENCES orders_dispatch.orders(id) ON DELETE CASCADE;
CREATE INDEX idx_damage_reports_order ON orders_dispatch.damage_reports(order_id, created_at DESC);
CREATE INDEX idx_damage_reports_mitra ON orders_dispatch.damage_reports(mitra_id, created_at DESC);

ALTER TABLE orders_dispatch.orders
    ADD COLUMN impostor_reported_at TIMESTAMPTZ,
    ADD COLUMN impostor_note TEXT;

-- Pencairan ditahan selama laporan identitas diperiksa.
ALTER TABLE partner.mitras
    ADD COLUMN payout_frozen_at TIMESTAMPTZ,
    ADD COLUMN payout_frozen_reason TEXT;

-- Ganti rugi kerusakan boleh melebihi harga pesanan, jadi tidak mengurangi jatah refund pesanan.
ALTER TABLE ledger_payments.refunds
    ADD COLUMN damage_report_id UUID UNIQUE;

ALTER TABLE trust_ops.support_tickets
    ADD COLUMN audience TEXT NOT NULL DEFAULT 'customer' CHECK (audience IN ('customer', 'mitra')),
    ADD COLUMN resolved_at TIMESTAMPTZ;
UPDATE trust_ops.support_tickets SET audience = 'mitra' WHERE category = 'PELANGGAN';
CREATE INDEX idx_support_tickets_account ON trust_ops.support_tickets(account_id, created_at DESC);
CREATE INDEX idx_support_messages_ticket ON trust_ops.support_messages(ticket_id, created_at);

-- Jeda karena laporan "yang datang orang lain"; mencabutnya juga membuka pencairan.
ALTER TABLE partner.offer_penalties ADD COLUMN impostor_order_id UUID;
