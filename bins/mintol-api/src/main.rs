use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use serde::Serialize;
use shared::{AppConfig, AppError, init_tracing};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower_http::trace::TraceLayer;
use utoipa::{OpenApi, ToSchema};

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
struct ApiDoc;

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
    Json(ApiDoc::openapi())
}

fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/health/ready", get(health_ready))
        .route("/openapi.json", get(openapi_json))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn connect_dependencies(config: &AppConfig) -> AppState {
    let db = match &config.database_url {
        Some(url) => match PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(3))
            .connect(url)
            .await
        {
            Ok(pool) => Some(pool),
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

    AppState { db, redis }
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

    let state = Arc::new(connect_dependencies(&config).await);
    let app = build_router(state);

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
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn health_endpoint_returns_ok() {
        let state = Arc::new(AppState {
            db: None,
            redis: None,
        });
        let app = build_router(state);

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
        let app = build_router(state);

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
    async fn openapi_endpoint_serves_valid_spec() {
        let state = Arc::new(AppState {
            db: None,
            redis: None,
        });
        let app = build_router(state);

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
    }
}
