//! Chat dan kabar yang masa simpannya habis atau pemiliknya menghapus akun.

use shared::AppResult;
use sqlx::PgPool;
use uuid::Uuid;

const CHAT_DAYS: i32 = 183;

pub async fn purge_old_chats(pool: &PgPool) -> AppResult<u64> {
    let result = sqlx::query(
        "DELETE FROM realtime_comms.order_messages
         WHERE created_at < NOW() - make_interval(days => $1)",
    )
    .bind(CHAT_DAYS)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub async fn remove_account_data(
    pool: &PgPool,
    account_id: Uuid,
    customer_order_ids: &[Uuid],
) -> AppResult<()> {
    sqlx::query("DELETE FROM realtime_comms.order_messages WHERE order_id = ANY($1)")
        .bind(customer_order_ids)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM realtime_comms.notifications WHERE account_id = $1")
        .bind(account_id)
        .execute(pool)
        .await?;
    Ok(())
}
