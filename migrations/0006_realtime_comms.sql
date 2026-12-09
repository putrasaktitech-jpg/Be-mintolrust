-- Domain: realtime_comms
-- Menyimpan chat in-app tersensor (body_masked) dan riwayat notifikasi push/inbox.
-- Catatan DOMA: `order_id` dan `account_id` disimpan sebagai UUID referensi tanpa FK lintas schema.

CREATE TABLE realtime_comms.order_messages (
    id               UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id         UUID NOT NULL,
    sender_role      TEXT NOT NULL CHECK (sender_role IN ('CUSTOMER', 'MITRA', 'SYSTEM')),
    body_masked      TEXT NOT NULL,
    contact_flagged  BOOLEAN NOT NULL DEFAULT FALSE,
    read_at          TIMESTAMPTZ,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_order_messages_order_created ON realtime_comms.order_messages(order_id, created_at ASC);

CREATE TABLE realtime_comms.notifications (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id  UUID NOT NULL,
    audience    TEXT NOT NULL CHECK (audience IN ('customer', 'mitra', 'admin')),
    title       TEXT NOT NULL,
    body        TEXT NOT NULL,
    kind        TEXT NOT NULL,
    data_json   JSONB NOT NULL DEFAULT '{}'::jsonb,
    read_at     TIMESTAMPTZ,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_notifications_account_created ON realtime_comms.notifications(account_id, created_at DESC);
