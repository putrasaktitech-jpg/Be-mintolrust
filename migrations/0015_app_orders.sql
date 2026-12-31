-- Data pesanan, mitra, dan unggahan yang dibutuhkan aplikasi Mintol.

-- 1. Pesanan: kontak, alamat lengkap, dan catatan. Titik peta boleh kosong.
ALTER TABLE orders_dispatch.orders
    ALTER COLUMN location DROP NOT NULL,
    ADD COLUMN contact_name TEXT NOT NULL DEFAULT '',
    ADD COLUMN address_line TEXT NOT NULL DEFAULT '',
    ADD COLUMN address_note TEXT,
    ADD COLUMN access_note TEXT,
    ADD COLUMN area_label TEXT NOT NULL DEFAULT '',
    ADD COLUMN notes TEXT,
    ADD COLUMN dest_address_note TEXT,
    ADD COLUMN dest_area_label TEXT,
    ADD COLUMN payment_method TEXT,
    ADD COLUMN cancel_reason TEXT,
    ADD COLUMN customer_confirmed_done_at TIMESTAMPTZ,
    -- Tidak ada mitra di jam yang dipilih; pelanggan diminta memilih jam lain.
    ADD COLUMN needs_slot_at TIMESTAMPTZ,
    ADD COLUMN mitra_location GEOGRAPHY(Point, 4326),
    ADD COLUMN mitra_located_at TIMESTAMPTZ,
    ADD COLUMN payment_nudged_at TIMESTAMPTZ;

CREATE INDEX idx_orders_visit ON orders_dispatch.orders(visit_date, visit_slot)
    WHERE status IN ('SEARCHING', 'ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS');

-- 2. Biaya tambahan yang ditarik mitra tidak lagi tercatat sebagai penolakan pelanggan.
ALTER TABLE orders_dispatch.order_extras
    DROP CONSTRAINT order_extras_status_check,
    ADD CONSTRAINT order_extras_status_check
        CHECK (status IN ('PENDING', 'APPROVED', 'DECLINED', 'WITHDRAWN')),
    ADD COLUMN photo_media_id UUID;

ALTER TABLE orders_dispatch.order_photos
    ADD COLUMN media_id UUID;

ALTER TABLE orders_dispatch.order_offers
    ADD COLUMN is_preferred BOOLEAN NOT NULL DEFAULT FALSE,
    -- Tawaran untuk hari lain atau saat mitra offline: diam tidak dihukum.
    ADD COLUMN no_penalty BOOLEAN NOT NULL DEFAULT FALSE;

-- Mitra yang melaporkan pelanggan tidak ditawari pesanannya lagi.
ALTER TABLE orders_dispatch.customer_flags
    ADD COLUMN mitra_id UUID,
    ADD COLUMN order_id UUID;

-- 3. Mitra: tipe AC yang dikuasai, umur posisi, dan foto selfie terakhir.
ALTER TABLE partner.mitras
    ADD COLUMN ac_types TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN located_at TIMESTAMPTZ,
    ADD COLUMN last_online_at TIMESTAMPTZ,
    ADD COLUMN last_selfie_media_id UUID;

-- 4. Unggahan dari aplikasi, dan bukti sekali pakai bahwa foto diambil langsung dari kamera.
ALTER TABLE trust_ops.media_objects
    DROP CONSTRAINT media_objects_purpose_check,
    ADD CONSTRAINT media_objects_purpose_check CHECK (purpose IN (
        'KTP', 'SELFIE', 'SKCK', 'VIDEO_CONSENT', 'LICENSE', 'PRACTICAL',
        'JOB_BEFORE', 'JOB_AFTER', 'WARRANTY', 'DAMAGE', 'EXTRAS',
        'LISTING', 'AC_LABEL', 'FILTER', 'COMMUNITY', 'ORDER_INTAKE'
    )),
    ADD COLUMN capture_order_id UUID,
    ADD COLUMN live_capture BOOLEAN NOT NULL DEFAULT FALSE;

CREATE TABLE trust_ops.capture_tokens (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id   UUID NOT NULL,
    purpose      TEXT NOT NULL,
    order_id     UUID,
    expires_at   TIMESTAMPTZ NOT NULL,
    used_at      TIMESTAMPTZ,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
