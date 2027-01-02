//! Masa simpan data mitra dan penutupan akunnya.

use shared::AppResult;
use sqlx::PgPool;
use uuid::Uuid;

const SKCK_DAYS: i32 = 7;
const REJECTED_DAYS: i32 = 30;
const LOCATION_HOURS: i32 = 24;
const CLOSED_NAME: &str = "Partner Mintol";

/// Posisi terakhir hanya dibutuhkan selama mitra online.
pub async fn clear_idle_locations(pool: &PgPool) -> AppResult<u64> {
    let result = sqlx::query(
        "UPDATE partner.mitras SET current_location = NULL, located_at = NULL
         WHERE current_location IS NOT NULL
           AND (NOT is_online OR located_at IS NULL
                OR located_at < NOW() - make_interval(hours => $1))",
    )
    .bind(LOCATION_HOURS)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Melepas tautan foto SKCK yang sudah diperiksa dan semua berkas pendaftaran yang ditolak;
/// pemanggil menghapus berkas yang dikembalikan.
pub async fn take_expired_documents(pool: &PgPool) -> AppResult<Vec<Uuid>> {
    let mut media: Vec<Uuid> = sqlx::query_scalar(
        "WITH old AS (
             SELECT id, skck_media_id FROM partner.mitra_kyc_checks
             WHERE skck_media_id IS NOT NULL AND NOT skck_is_receipt
               AND skck_verified_at < NOW() - make_interval(days => $1)
             FOR UPDATE)
         UPDATE partner.mitra_kyc_checks k SET skck_media_id = NULL
         FROM old WHERE k.id = old.id RETURNING old.skck_media_id",
    )
    .bind(SKCK_DAYS)
    .fetch_all(pool)
    .await?;
    let rejected: Vec<Vec<Option<Uuid>>> = sqlx::query_scalar(
        "DELETE FROM partner.mitra_kyc_checks k USING partner.mitras m
         WHERE m.id = k.mitra_id AND m.status = 'REGISTERING' AND m.rejection_reason IS NOT NULL
           AND m.reviewed_at < NOW() - make_interval(days => $1)
         RETURNING ARRAY[k.ktp_media_id, k.selfie_media_id, k.skck_media_id, k.video_consent_media_id]",
    )
    .bind(REJECTED_DAYS)
    .fetch_all(pool)
    .await?;
    media.extend(rejected.into_iter().flatten().flatten());
    Ok(media)
}

/// Video yang memuat pernyataan mitra, disimpan 365 hari setelah akun ditutup sebagai bukti.
pub async fn list_pledge_videos(pool: &PgPool, mitra_id: Uuid) -> AppResult<Vec<Uuid>> {
    let media = sqlx::query_scalar(
        "SELECT media_id FROM partner.skill_videos
         WHERE mitra_id = $1 AND pledge_confirmed_at IS NOT NULL AND media_id IS NOT NULL",
    )
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    Ok(media)
}

/// Menutup akun mitra dan mengosongkan data pribadinya. Sandi satu arah NIK mitra yang diblokir
/// pindah ke daftar blokir supaya tidak bisa mendaftar lagi.
pub async fn close_mitra(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO partner.partner_blacklist (nik_hash, reason)
         SELECT DISTINCT k.nik_hash, COALESCE(m.suspend_reason, 'Diblokir sebelum akun dihapus.')
         FROM partner.mitra_kyc_checks k JOIN partner.mitras m ON m.id = k.mitra_id
         WHERE m.id = $1 AND m.status = 'BANNED'
         ON CONFLICT (nik_hash) DO NOTHING",
    )
    .bind(mitra_id)
    .execute(&mut *tx)
    .await?;
    for statement in [
        "DELETE FROM partner.mitra_kyc_checks WHERE mitra_id = $1",
        "DELETE FROM partner.mitra_bank_accounts WHERE mitra_id = $1",
        "DELETE FROM partner.mitra_qualifications WHERE mitra_id = $1",
        "DELETE FROM partner.mitra_invites WHERE mitra_id = $1",
        "DELETE FROM partner.mitra_services WHERE mitra_id = $1",
        "DELETE FROM partner.customer_favorites WHERE mitra_id = $1",
        "DELETE FROM partner.skill_videos WHERE mitra_id = $1 AND pledge_confirmed_at IS NULL",
        "UPDATE partner.skill_videos SET device_id = NULL, lat = NULL, lng = NULL,
                sim_media_id = NULL, stnk_media_id = NULL, vehicle_plate = NULL
         WHERE mitra_id = $1",
    ] {
        sqlx::query(statement)
            .bind(mitra_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE partner.mitras SET account_id = NULL, phone_e164 = 'deleted:' || id::text, name = $2,
                bio = NULL, gender = 'UNKNOWN', categories = '{}', services = '{}', ac_types = '{}',
                is_online = FALSE, current_location = NULL, located_at = NULL,
                last_selfie_at = NULL, last_selfie_r2_key = NULL, last_selfie_media_id = NULL,
                status = 'SUSPENDED', closed_at = NOW(), updated_at = NOW()
         WHERE id = $1",
    )
    .bind(mitra_id)
    .bind(CLOSED_NAME)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
