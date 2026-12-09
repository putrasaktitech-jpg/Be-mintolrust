use std::{net::SocketAddr, sync::Arc, time::Duration};

use adapters::{CitcallOtpSender, FallbackOtpSender, LogOtpSender, MetaWaOtpSender, OtpSender};
use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use identity::{IdentityApiDoc, IdentityConfig, IdentityService, JwtKeys, OtpRateLimitConfig};
use serde::Serialize;
use shared::{AppConfig, AppError, init_tracing};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tower_http::trace::TraceLayer;
use utoipa::{OpenApi, ToSchema};

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

#[derive(Clone)]
struct AppState {
    db: Option<PgPool>,
    redis: Option<redis::aio::ConnectionManager>,
}

#[derive(Debug, Serialize, ToSchema)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
}

#[derive(Debug, Serialize, ToSchema)]
struct ReadinessResponse {
    status: &'static str,
    postgres: &'static str,
    redis: &'static str,
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Mintol API",
        version = "0.1.0",
        description = "API Backend Produksi Mintol (Modular Monolith Rust)"
    ),
    paths(health, health_ready),
    components(schemas(HealthResponse, ReadinessResponse, shared::ErrorResponse))
)]
struct BaseApiDoc;

#[utoipa::path(
    get,
    path = "/health",
    tag = "system",
    responses(
        (status = 200, description = "Liveness probe berhasil", body = HealthResponse)
    )
)]
async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        service: "mintol-api",
    })
}

#[utoipa::path(
    get,
    path = "/health/ready",
    tag = "system",
    responses(
        (status = 200, description = "Database dan Redis siap melayani trafik", body = ReadinessResponse),
        (status = 503, description = "Dependensi infrastruktur belum siap", body = ReadinessResponse)
    )
)]
async fn health_ready(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let pg_ok = match &state.db {
        Some(pool) => sqlx::query("SELECT 1").execute(pool).await.is_ok(),
        None => false,
    };

    let redis_ok = match &state.redis {
        Some(conn) => {
            let mut client = conn.clone();
            redis::cmd("PING")
                .query_async::<String>(&mut client)
                .await
                .is_ok()
        }
        None => false,
    };

    let ready = pg_ok && redis_ok;
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    (
        status,
        Json(ReadinessResponse {
            status: if ready { "ready" } else { "not_ready" },
            postgres: if pg_ok { "up" } else { "down" },
            redis: if redis_ok { "up" } else { "down" },
        }),
    )
}

async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    let mut doc = BaseApiDoc::openapi();
    doc.merge(IdentityApiDoc::openapi());
    Json(doc)
}

fn build_otp_sender(config: &AppConfig) -> Arc<dyn OtpSender> {
    if config.otp_sender.eq_ignore_ascii_case("wa_meta") {
        let primary = MetaWaOtpSender {
            phone_number_id: std::env::var("WA_PHONE_NUMBER_ID").unwrap_or_default(),
            access_token: std::env::var("WA_CLOUD_TOKEN").unwrap_or_default(),
        };
        let fallback = CitcallOtpSender {
            api_key: std::env::var("CITCALL_API_KEY").unwrap_or_default(),
        };
        Arc::new(FallbackOtpSender::new(
            Box::new(primary),
            Box::new(fallback),
        ))
    } else {
        Arc::new(LogOtpSender)
    }
}

fn build_jwt_keys(config: &AppConfig) -> Result<JwtKeys, AppError> {
    match (&config.jwt_private_key_pem, &config.jwt_public_key_pem) {
        (Some(priv_pem), Some(pub_pem)) => JwtKeys::from_pem(priv_pem, pub_pem),
        _ => {
            tracing::warn!(
                "JWT_PRIVATE_KEY_PEM/JWT_PUBLIC_KEY_PEM kosong; memakai kunci EdDSA sementara (khusus dev)"
            );
            JwtKeys::generate_ephemeral()
        }
    }
}

fn build_router(state: Arc<AppState>, identity_service: Option<Arc<IdentityService>>) -> Router {
    let mut app = Router::new()
        .route("/health", get(health))
        .route("/health/ready", get(health_ready))
        .route("/openapi.json", get(openapi_json))
        .with_state(state);

    if let Some(svc) = identity_service {
        app = app.nest("/v1", identity::router(svc));
    }

    app.layer(TraceLayer::new_for_http())
}

async fn connect_dependencies(config: &AppConfig) -> Result<AppState, AppError> {
    let db = match &config.database_url {
        Some(url) => match PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(3))
            .connect(url)
            .await
        {
            Ok(pool) => {
                MIGRATOR.run(&pool).await.map_err(|err| {
                    AppError::Internal(format!("Gagal menjalankan migrasi SQLx: {err}"))
                })?;
                tracing::info!("migrasi SQLx berhasil diverifikasi");
                Some(pool)
            }
            Err(err) => {
                tracing::warn!(error = %err, "postgres belum terhubung saat startup");
                None
            }
        },
        None => None,
    };

    let redis = match &config.redis_url {
        Some(url) => match redis::Client::open(url.as_str()) {
            Ok(client) => match redis::aio::ConnectionManager::new(client).await {
                Ok(manager) => Some(manager),
                Err(err) => {
                    tracing::warn!(error = %err, "redis connection manager gagal dibuat saat startup");
                    None
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "format REDIS_URL tidak valid");
                None
            }
        },
        None => None,
    };

    Ok(AppState { db, redis })
}

async fn shutdown_signal() {
    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::error!(error = %err, "gagal mendengarkan sinyal Ctrl+C");
    }
    tracing::info!("sinyal shutdown diterima, menghentikan mintol-api dengan aman");
}

#[tokio::main]
async fn main() -> Result<(), AppError> {
    let config = AppConfig::from_env()?;
    init_tracing(config.app_env);

    let state = Arc::new(connect_dependencies(&config).await?);
    let jwt = build_jwt_keys(&config)?;

    let identity_service = match (&state.db, &state.redis) {
        (Some(pool), Some(redis)) => Some(Arc::new(IdentityService {
            pool: pool.clone(),
            redis: redis.clone(),
            jwt,
            otp_sender: build_otp_sender(&config),
            config: IdentityConfig {
                otp_pepper: config.otp_pepper.clone(),
                demo_login_phones: config.demo_login_phones.clone(),
                enforce_device_integrity: config.enforce_device_integrity,
                rate_limit: OtpRateLimitConfig::default(),
            },
        })),
        _ => {
            tracing::warn!("modul identity tidak aktif karena Postgres/Redis belum terhubung");
            None
        }
    };

    let app = build_router(state, identity_service);

    let addr: SocketAddr = config
        .bind_addr()
        .parse()
        .map_err(|_| AppError::Internal("Alamat bind API tidak valid.".to_owned()))?;

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| AppError::Internal(format!("Gagal bind TCP listener: {err}")))?;

    tracing::info!(
        env = config.app_env.as_str(),
        %addr,
        domains = ?[
            identity::DOMAIN,
            partner::DOMAIN,
            catalog_pricing::DOMAIN,
            orders_dispatch::DOMAIN,
            realtime_comms::DOMAIN,
            ledger_payments::DOMAIN,
            trust_ops::DOMAIN,
        ],
        "mintol-api berjalan"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|err| AppError::Internal(format!("Server HTTP berhenti dengan error: {err}")))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn health_endpoint_returns_ok() {
        let state = Arc::new(AppState {
            db: None,
            redis: None,
        });
        let app = build_router(state, None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn health_ready_returns_503_when_dependencies_missing() {
        let state = Arc::new(AppState {
            db: None,
            redis: None,
        });
        let app = build_router(state, None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn openapi_endpoint_includes_identity_paths() {
        let state = Arc::new(AppState {
            db: None,
            redis: None,
        });
        let app = build_router(state, None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("/v1/auth/otp/request"));
        assert!(text.contains("/v1/auth/refresh"));
        assert!(text.contains("/v1/pin/login"));
        assert!(text.contains("/v1/consents"));
    }

    #[tokio::test]
    #[ignore = "Memerlukan PostgreSQL Docker lokal aktif (jalankan: cargo test --workspace -- --ignored)"]
    async fn migrations_and_constraints_verify_against_postgres() {
        let config = AppConfig::from_env().unwrap();
        let db_url = config
            .database_url
            .expect("DATABASE_URL wajib ada di .env untuk tes migrasi");

        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect(&db_url)
            .await
            .unwrap();

        MIGRATOR.run(&pool).await.unwrap();

        let ledger_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ledger_payments.ledger_accounts")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(ledger_count >= 9);

        let service_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM catalog_pricing.services")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(service_count >= 2);

        let district_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM catalog_pricing.wilayah_districts")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(district_count >= 6);

        let postgis_version: String = sqlx::query_scalar("SELECT PostGIS_Version()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!postgis_version.is_empty());
    }
}
