use chrono::Utc;
use redis::{AsyncCommands, aio::ConnectionManager};
use shared::{AppError, AppResult};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct OtpRateLimitConfig {
    pub window_secs: i64,
    pub max_requests_per_window: i64,
    pub enforce_resend_cooldown: bool,
}

impl Default for OtpRateLimitConfig {
    fn default() -> Self {
        Self {
            window_secs: 10 * 60,
            max_requests_per_window: 3,
            enforce_resend_cooldown: true,
        }
    }
}

/// Memeriksa rate limit OTP 3 lapis di Redis (`IP` + `Phone` + `DeviceId`),
/// serta jeda resend progresif per nomor HP (`60s` -> `5m` -> `30m`).
pub async fn check_and_record_otp_rate_limit(
    redis: &mut ConnectionManager,
    ip: &str,
    phone_e164: &str,
    device_id: &str,
    cfg: &OtpRateLimitConfig,
) -> AppResult<()> {
    let now_ms = Utc::now().timestamp_millis();
    let window_ms = cfg.window_secs * 1000;
    let min_score = now_ms - window_ms;

    // 1. Cek sliding window 3 lapis independen (IP, Phone, DeviceId)
    let keys = [
        format!("otp_rl:ip:{ip}"),
        format!("otp_rl:phone:{phone_e164}"),
        format!("otp_rl:device:{device_id}"),
    ];

    for key in &keys {
        let count = sliding_window_count(redis, key, min_score).await?;
        if count >= cfg.max_requests_per_window {
            return Err(AppError::RateLimited);
        }
    }

    // 2. Cek jeda resend progresif per nomor HP (60 detik -> 5 menit -> 30 menit)
    let cooldown_key = format!("otp_cd:{phone_e164}");
    let step_key = format!("otp_cd_step:{phone_e164}");

    if cfg.enforce_resend_cooldown {
        let ttl: i64 = redis
            .ttl(&cooldown_key)
            .await
            .map_err(|err| AppError::ExternalService(format!("Redis rate-limit gagal: {err}")))?;
        if ttl > 0 {
            return Err(AppError::RateLimited);
        }
    }

    // 3. Catat hit ke ketiga sliding window secara atomik setelah seluruh cek lolos
    let member = format!("{now_ms}:{}", Uuid::new_v4());
    let mut pipe = redis::pipe();
    pipe.atomic();
    for key in &keys {
        pipe.zrembyscore(key, "-inf", min_score)
            .zadd(key, &member, now_ms)
            .expire(key, cfg.window_secs);
    }

    if cfg.enforce_resend_cooldown {
        let current_step: i64 = redis.get(&step_key).await.unwrap_or(0);
        let next_cooldown_secs = cooldown_for_step(current_step);
        pipe.set_ex(&cooldown_key, 1_i64, next_cooldown_secs as u64)
            .set_ex(&step_key, current_step + 1, 3600_u64);
    }

    let _: () = pipe
        .query_async(redis)
        .await
        .map_err(|err| AppError::ExternalService(format!("Redis rate-limit write gagal: {err}")))?;

    Ok(())
}

async fn sliding_window_count(
    redis: &mut ConnectionManager,
    key: &str,
    min_score: i64,
) -> AppResult<i64> {
    let (_, count): (i64, i64) = redis::pipe()
        .atomic()
        .zrembyscore(key, "-inf", min_score)
        .zcard(key)
        .query_async(redis)
        .await
        .map_err(|err| AppError::ExternalService(format!("Redis sliding-window gagal: {err}")))?;
    Ok(count)
}

#[must_use]
pub const fn cooldown_for_step(step: i64) -> i64 {
    match step {
        0 => 60,
        1 => 300,
        _ => 1800,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progressive_cooldown_matches_spec() {
        assert_eq!(cooldown_for_step(0), 60);
        assert_eq!(cooldown_for_step(1), 300);
        assert_eq!(cooldown_for_step(2), 1800);
        assert_eq!(cooldown_for_step(5), 1800);
    }
}
