-- Domain: ledger_payments
-- Tarik saldo yang diminta mitra sendiri dari aplikasi. Kumpulannya berisi satu baris dan
-- `approved_by` kosong; pencairan pekanan oleh admin tetap tanpa potongan.
ALTER TABLE ledger_payments.payout_items
    ADD COLUMN admin_fee_rp BIGINT NOT NULL DEFAULT 0 CHECK (admin_fee_rp >= 0),
    ADD COLUMN is_quest_reward BOOLEAN NOT NULL DEFAULT FALSE,
    ADD CONSTRAINT payout_items_fee_below_amount CHECK (admin_fee_rp < amount_rp);

INSERT INTO ledger_payments.ledger_accounts (code, owner_id, account_type)
VALUES ('REVENUE:PAYOUT_FEE', NULL, 'REVENUE')
ON CONFLICT (code) DO NOTHING;
