-- Bayar dari DOKU Wallet milik pelanggan (Embedded Wallet). Fitur mati sampai DOKU_EMBEDDED_WALLET=true.

-- 1. Pilihan bayar per order. Uangnya sendiri dicatat di schema ledger_payments.
ALTER TABLE orders_dispatch.orders
    ADD COLUMN wallet_status TEXT NOT NULL DEFAULT 'NONE'
        CHECK (wallet_status IN ('NONE', 'WAITING', 'HELD', 'SHORT', 'FAILED', 'DONE')),
    ADD COLUMN wallet_next_at TIMESTAMPTZ;

CREATE INDEX idx_orders_wallet_open ON orders_dispatch.orders(visit_date, created_at)
    WHERE wallet_status IN ('WAITING', 'HELD', 'SHORT');

-- 2. Tagihan yang dibayar dari DOKU Wallet.
ALTER TABLE ledger_payments.payment_invoices
    DROP CONSTRAINT payment_invoices_method_check,
    ADD CONSTRAINT payment_invoices_method_check
        CHECK (method IN ('QRIS', 'VA', 'SIMULATOR', 'WALLET'));

-- 3. Sambungan akun DOKU. Kode dan token disimpan terenkripsi (AES-256-GCM).
CREATE TABLE ledger_payments.wallet_links (
    account_id               UUID PRIMARY KEY,
    status                   TEXT NOT NULL CHECK (status IN ('OTP', 'PIN', 'BINDING', 'LINKED', 'EXPIRED')),
    ref                      TEXT NOT NULL UNIQUE,
    reference_no             TEXT,
    name                     TEXT NOT NULL,
    doku_account_id          TEXT,
    link_id                  TEXT,
    auth_code_enc            TEXT,
    confirm_hash             TEXT,
    access_token_enc         TEXT,
    access_token_expires_at  TIMESTAMPTZ,
    refresh_token_enc        TEXT,
    renewing_until           TIMESTAMPTZ,
    unlink_ref               TEXT,
    unlink_reference_no      TEXT,
    linked_at                TIMESTAMPTZ,
    created_at               TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at               TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Satu DOKU Wallet hanya untuk satu akun Mintol.
CREATE UNIQUE INDEX uq_wallet_links_doku_account ON ledger_payments.wallet_links(doku_account_id)
    WHERE status = 'LINKED';

-- 4. Uang yang ditahan di DOKU. `op` = perintah ke DOKU yang hasilnya belum pasti.
CREATE TABLE ledger_payments.wallet_holds (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id    UUID NOT NULL,
    order_id      UUID NOT NULL,
    order_code    TEXT NOT NULL,
    invoice_id    UUID REFERENCES ledger_payments.payment_invoices(id) ON DELETE RESTRICT,
    hold_ref      TEXT NOT NULL UNIQUE,
    reference_no  TEXT,
    amount_rp     BIGINT NOT NULL CHECK (amount_rp > 0),
    captured_rp   BIGINT CHECK (captured_rp > 0 AND captured_rp <= amount_rp),
    status        TEXT NOT NULL CHECK (status IN ('PENDING', 'HELD', 'CAPTURED', 'VOIDED', 'FAILED')),
    expires_at    TIMESTAMPTZ,
    op            TEXT CHECK (op IN ('AUTH', 'CAPTURE', 'VOID')),
    op_ref        TEXT,
    op_amount_rp  BIGINT,
    op_at         TIMESTAMPTZ,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (status <> 'PENDING' OR op IS NOT NULL),
    CHECK (status <> 'CAPTURED' OR (captured_rp IS NOT NULL AND invoice_id IS NOT NULL))
);

-- Uang pelanggan tidak pernah ditahan dua kali untuk order yang sama.
CREATE UNIQUE INDEX uq_wallet_holds_one_live ON ledger_payments.wallet_holds(order_id)
    WHERE status IN ('PENDING', 'HELD');
CREATE INDEX idx_wallet_holds_account ON ledger_payments.wallet_holds(account_id, created_at DESC);
CREATE INDEX idx_wallet_holds_open_op ON ledger_payments.wallet_holds(op_at) WHERE op IS NOT NULL;
CREATE INDEX idx_wallet_holds_captured ON ledger_payments.wallet_holds(invoice_id) WHERE status = 'CAPTURED';
