-- Langganan rutin, catatan rumah, pengingat servis, dan asisten keluhan.

CREATE TABLE orders_dispatch.service_plans (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    customer_id     UUID NOT NULL,
    source_order_id UUID NOT NULL REFERENCES orders_dispatch.orders(id),
    last_order_id   UUID NOT NULL REFERENCES orders_dispatch.orders(id),
    service_code    TEXT NOT NULL,
    variant_code    TEXT NOT NULL,
    units           INT NOT NULL CHECK (units > 0),
    contact_name    TEXT NOT NULL,
    address_line    TEXT NOT NULL,
    address_note    TEXT,
    access_note     TEXT,
    district_code   TEXT NOT NULL,
    lat             DOUBLE PRECISION,
    lng             DOUBLE PRECISION,
    visit_slot      TEXT NOT NULL CHECK (visit_slot IN ('PAGI', 'SIANG', 'SORE', 'MALAM')),
    interval_days   INT NOT NULL CHECK (interval_days > 0),
    next_date       DATE NOT NULL,
    cancelled_at    TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX uq_service_plans_active
    ON orders_dispatch.service_plans(customer_id, service_code, district_code, address_line)
    WHERE cancelled_at IS NULL;
CREATE INDEX idx_service_plans_due ON orders_dispatch.service_plans(next_date) WHERE cancelled_at IS NULL;

CREATE TABLE orders_dispatch.home_items (
    customer_id  UUID NOT NULL,
    service_code TEXT NOT NULL,
    units        INT NOT NULL CHECK (units BETWEEN 0 AND 30),
    -- Kosong = pelanggan tidak ingat.
    last_done_at TIMESTAMPTZ,
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (customer_id, service_code)
);

CREATE TABLE orders_dispatch.customer_reminders (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    customer_id UUID NOT NULL,
    kind        TEXT NOT NULL,
    sent_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_customer_reminders ON orders_dispatch.customer_reminders(customer_id, sent_at DESC);

CREATE TABLE catalog_pricing.diagnosis_chats (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id   UUID NOT NULL,
    entries_json JSONB NOT NULL,
    -- Terisi setelah ada kesimpulan; 'none' bila jasanya belum ada.
    service_code TEXT,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_diagnosis_chats_account ON catalog_pricing.diagnosis_chats(account_id, updated_at DESC);

-- Permintaan "kabari saya" dari katalog dan asisten hanya menyebut kategori.
ALTER TABLE catalog_pricing.service_demands
    ALTER COLUMN service_code DROP NOT NULL,
    ALTER COLUMN district_code DROP NOT NULL,
    ADD COLUMN category TEXT,
    ADD COLUMN chat_id UUID UNIQUE REFERENCES catalog_pricing.diagnosis_chats(id) ON DELETE SET NULL,
    ADD COLUMN summary TEXT,
    ADD COLUMN wants_notice BOOLEAN NOT NULL DEFAULT FALSE,
    ADD CONSTRAINT service_demands_has_target CHECK (service_code IS NOT NULL OR category IS NOT NULL);
CREATE UNIQUE INDEX uq_service_demands_category
    ON catalog_pricing.service_demands(account_id, category) WHERE wants_notice AND chat_id IS NULL;
