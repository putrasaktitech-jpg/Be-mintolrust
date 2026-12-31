//! Alamat tersimpan pelanggan. Nama wilayah diterjemahkan pemanggil lewat `catalog_pricing`.

use shared::{AppError, AppResult, LatLng};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub const MAX_SAVED_ADDRESSES: i64 = 10;

#[derive(Debug, Clone, FromRow)]
pub struct AddressRow {
    pub id: Uuid,
    pub label: String,
    pub contact_name: String,
    pub address_line: String,
    pub address_note: String,
    pub access_note: String,
    pub district_code: String,
    pub is_default: bool,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct NewAddress {
    pub label: String,
    pub contact_name: String,
    pub address_line: String,
    pub address_note: String,
    pub access_note: String,
    pub district_code: String,
    pub location: LocationChange,
    pub is_default: bool,
}

/// `None` berarti kolom itu tidak diubah.
#[derive(Debug, Clone, Default)]
pub struct AddressPatch {
    pub label: Option<String>,
    pub contact_name: Option<String>,
    pub address_line: Option<String>,
    pub address_note: Option<String>,
    pub access_note: Option<String>,
    pub district_code: Option<String>,
    pub location: LocationChange,
    pub make_default: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub enum LocationChange {
    #[default]
    Keep,
    Clear,
    Set(LatLng),
}

impl LocationChange {
    fn parts(self) -> (bool, Option<f64>, Option<f64>) {
        match self {
            Self::Keep => (false, None, None),
            Self::Clear => (true, None, None),
            Self::Set(p) => (true, Some(p.lng), Some(p.lat)),
        }
    }
}

const COLUMNS: &str =
    "id, label, contact_name, address_line, address_note, access_note, district_code,
    is_default, ST_Y(location::geometry) AS lat, ST_X(location::geometry) AS lng";

pub async fn list_addresses(pool: &PgPool, account_id: Uuid) -> AppResult<Vec<AddressRow>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM identity.customer_addresses
         WHERE account_id = $1
         ORDER BY is_default DESC, last_used_at DESC
         LIMIT $2"
    );
    let rows = sqlx::query_as(&sql)
        .bind(account_id)
        .bind(MAX_SAVED_ADDRESSES)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// Jalan dan kecamatan yang sama memperbarui alamat lama, bukan menggandakannya.
pub async fn save_address(
    pool: &PgPool,
    account_id: Uuid,
    input: &NewAddress,
) -> AppResult<AddressRow> {
    let mut tx = pool.begin().await?;
    lock_account_tx(&mut tx, account_id).await?;
    let (count, exists): (i64, bool) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(BOOL_OR(address_line = $2 AND district_code = $3), FALSE)
         FROM identity.customer_addresses
         WHERE account_id = $1",
    )
    .bind(account_id)
    .bind(&input.address_line)
    .bind(&input.district_code)
    .fetch_one(&mut *tx)
    .await?;
    if !exists && count >= MAX_SAVED_ADDRESSES {
        return Err(AppError::Conflict(format!(
            "Maksimal {MAX_SAVED_ADDRESSES} alamat. Hapus salah satu dulu."
        )));
    }

    let row = upsert_address_tx(&mut tx, account_id, input, count == 0).await?;
    tx.commit().await?;
    Ok(row)
}

/// Alamat yang baru dipakai memesan. Bila sudah penuh, alamat yang paling lama tidak dipakai
/// mengalah, supaya memesan tidak pernah gagal karena buku alamat.
pub async fn remember_address(
    pool: &PgPool,
    account_id: Uuid,
    input: &NewAddress,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    lock_account_tx(&mut tx, account_id).await?;
    let has_default: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM identity.customer_addresses
                       WHERE account_id = $1 AND is_default)",
    )
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    upsert_address_tx(&mut tx, account_id, input, !has_default).await?;
    sqlx::query(
        "DELETE FROM identity.customer_addresses WHERE id IN (
             SELECT id FROM identity.customer_addresses WHERE account_id = $1
             ORDER BY is_default DESC, last_used_at DESC OFFSET $2)",
    )
    .bind(account_id)
    .bind(MAX_SAVED_ADDRESSES)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn upsert_address_tx(
    tx: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
    input: &NewAddress,
    is_first: bool,
) -> AppResult<AddressRow> {
    let make_default = input.is_default || is_first;
    if make_default {
        clear_default_tx(tx, account_id).await?;
    }
    let (set_location, lng, lat) = input.location.parts();
    let sql = format!(
        "INSERT INTO identity.customer_addresses AS a
             (account_id, label, contact_name, address_line, address_note, access_note,
              district_code, is_default, location)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8,
                 ST_SetSRID(ST_MakePoint($10, $11), 4326)::geography)
         ON CONFLICT (account_id, address_line, district_code) DO UPDATE
         SET label = EXCLUDED.label,
             contact_name = EXCLUDED.contact_name,
             address_note = EXCLUDED.address_note,
             access_note = EXCLUDED.access_note,
             is_default = a.is_default OR EXCLUDED.is_default,
             location = CASE WHEN $9 THEN EXCLUDED.location ELSE a.location END,
             last_used_at = NOW()
         RETURNING {COLUMNS}"
    );
    let row = sqlx::query_as(&sql)
        .bind(account_id)
        .bind(&input.label)
        .bind(&input.contact_name)
        .bind(&input.address_line)
        .bind(&input.address_note)
        .bind(&input.access_note)
        .bind(&input.district_code)
        .bind(make_default)
        .bind(set_location)
        .bind(lng)
        .bind(lat)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row)
}

pub async fn update_address(
    pool: &PgPool,
    account_id: Uuid,
    address_id: Uuid,
    patch: &AddressPatch,
) -> AppResult<AddressRow> {
    let mut tx = pool.begin().await?;
    lock_account_tx(&mut tx, account_id).await?;
    if patch.make_default {
        clear_default_tx(&mut tx, account_id).await?;
    }
    let (set_location, lng, lat) = patch.location.parts();
    let sql = format!(
        "UPDATE identity.customer_addresses
         SET label = COALESCE($3, label),
             contact_name = COALESCE($4, contact_name),
             address_line = COALESCE($5, address_line),
             address_note = COALESCE($6, address_note),
             access_note = COALESCE($7, access_note),
             district_code = COALESCE($8, district_code),
             location = CASE WHEN $9 THEN ST_SetSRID(ST_MakePoint($10, $11), 4326)::geography
                             ELSE location END,
             is_default = is_default OR $12,
             last_used_at = CASE WHEN $12 THEN NOW() ELSE last_used_at END
         WHERE id = $1 AND account_id = $2
         RETURNING {COLUMNS}"
    );
    let row = sqlx::query_as(&sql)
        .bind(address_id)
        .bind(account_id)
        .bind(&patch.label)
        .bind(&patch.contact_name)
        .bind(&patch.address_line)
        .bind(&patch.address_note)
        .bind(&patch.access_note)
        .bind(&patch.district_code)
        .bind(set_location)
        .bind(lng)
        .bind(lat)
        .bind(patch.make_default)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|err| match err.as_database_error() {
            Some(db) if db.is_unique_violation() => {
                AppError::Conflict("Alamat ini sudah tersimpan.".to_owned())
            }
            _ => err.into(),
        })?
        .ok_or_else(address_not_found)?;
    tx.commit().await?;
    Ok(row)
}

/// Menghapus alamat utama menjadikan alamat yang terakhir dipakai sebagai penggantinya.
pub async fn delete_address(pool: &PgPool, account_id: Uuid, address_id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    lock_account_tx(&mut tx, account_id).await?;
    let was_default: bool = sqlx::query_scalar(
        "DELETE FROM identity.customer_addresses
         WHERE id = $1 AND account_id = $2
         RETURNING is_default",
    )
    .bind(address_id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(address_not_found)?;

    if was_default {
        sqlx::query(
            "UPDATE identity.customer_addresses SET is_default = TRUE
             WHERE id = (SELECT id FROM identity.customer_addresses
                         WHERE account_id = $1
                         ORDER BY last_used_at DESC
                         LIMIT 1)",
        )
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Dua permintaan bersamaan tidak boleh melewati batas jumlah atau membuat dua alamat utama.
async fn lock_account_tx(tx: &mut Transaction<'_, Postgres>, account_id: Uuid) -> AppResult<()> {
    sqlx::query("SELECT 1 FROM identity.accounts WHERE id = $1 AND deleted_at IS NULL FOR UPDATE")
        .bind(account_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AppError::Unauthorized)?;
    Ok(())
}

async fn clear_default_tx(tx: &mut Transaction<'_, Postgres>, account_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE identity.customer_addresses SET is_default = FALSE
         WHERE account_id = $1 AND is_default",
    )
    .bind(account_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn address_not_found() -> AppError {
    AppError::NotFound("Alamat tidak ditemukan.".to_owned())
}
