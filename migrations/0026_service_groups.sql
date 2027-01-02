-- Pesan bareng: tetangga berdekatan, satu jadwal, satu mitra, bayar masing-masing.

CREATE TABLE orders_dispatch.service_groups (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    code          TEXT NOT NULL UNIQUE,
    host_id       UUID NOT NULL,
    place_label   TEXT NOT NULL,
    area_label    TEXT NOT NULL,
    district_code TEXT NOT NULL,
    category      TEXT NOT NULL,
    location_mode TEXT NOT NULL CHECK (location_mode IN ('GEDUNG', 'CLUSTER')),
    -- Titik pusat radius; kosong sampai pembuat grup memesan dengan titik peta.
    anchor_lat    DOUBLE PRECISION,
    anchor_lng    DOUBLE PRECISION,
    visit_date    DATE NOT NULL,
    visit_slot    TEXT NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK ((anchor_lat IS NULL) = (anchor_lng IS NULL))
);

-- Nomor yang mendaftar di halaman undangan, menunggu masuk ke aplikasi. Nomornya disimpan
-- sebagai sidik, satu undangan per nomor.
CREATE TABLE orders_dispatch.group_pending_invites (
    phone_hash TEXT PRIMARY KEY,
    group_id   UUID NOT NULL REFERENCES orders_dispatch.service_groups(id),
    expires_at TIMESTAMPTZ NOT NULL
);

ALTER TABLE orders_dispatch.orders
    ADD COLUMN group_id UUID REFERENCES orders_dispatch.service_groups(id),
    ADD COLUMN stop_sequence INT,
    -- Pembuat grup boleh melihat kode mulai pesanan ini.
    ADD COLUMN delegate_code_to_host BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX idx_orders_group ON orders_dispatch.orders(group_id) WHERE group_id IS NOT NULL;
