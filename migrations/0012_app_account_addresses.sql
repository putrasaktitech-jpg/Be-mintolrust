-- Akun dan alamat sesuai yang dipakai aplikasi Mintol.

-- 1. Alamat tersimpan: titik peta boleh kosong, ada patokan dan satu alamat utama.
ALTER TABLE identity.customer_addresses
    ALTER COLUMN location DROP NOT NULL,
    ADD COLUMN address_note TEXT NOT NULL DEFAULT '',
    ADD COLUMN is_default BOOLEAN NOT NULL DEFAULT FALSE;

-- Jalan dan kecamatan yang sama diperbarui, bukan digandakan.
CREATE UNIQUE INDEX uq_customer_addresses_place
    ON identity.customer_addresses(account_id, address_line, district_code);
CREATE UNIQUE INDEX uq_customer_addresses_default
    ON identity.customer_addresses(account_id) WHERE is_default;

-- 2. HP yang pernah masuk dengan kode WhatsApp boleh masuk dengan PIN.
CREATE TABLE identity.trusted_devices (
    token_hash  TEXT PRIMARY KEY,
    account_id  UUID NOT NULL REFERENCES identity.accounts(id) ON DELETE CASCADE,
    expires_at  TIMESTAMPTZ NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_trusted_devices_account ON identity.trusted_devices(account_id);
