mod app;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use adapters::{
    AiVisionProvider, ApiCoIdEkyc, CitcallOtpSender, EkycProvider, FallbackOtpSender,
    GeminiFlashLiteClient, GoogleMapsClient, LocalMockEkycProvider, LocalMockMapsProvider,
    LocalMockObjectStorage, LogOtpSender, MapsProvider, MetaWaOtpSender, ObjectStorage,
    OpenMapsClient, OtpSender, R2ObjectStorage, ResilientAiProvider, build_payment_provider,
    push_provider_from_env,
};
use app::{AppApi, Links, PublicConfig};
use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use catalog_pricing::{CatalogApiDoc, CatalogService, MapsApiDoc, MapsProxyService};
use identity::{IdentityApiDoc, IdentityConfig, IdentityService, JwtKeys, OtpRateLimitConfig};
use ledger_payments::{LedgerApiDoc, LedgerService, WalletApiDoc, WalletService};
use orders_dispatch::{AftercareApiDoc, OrdersApiDoc, OrdersService};
use partner::{PartnerApiDoc, PartnerReviewApiDoc, PartnerService};
use realtime_comms::{RealtimeApiDoc, RealtimeHub, RealtimeService};
use serde::Serialize;
use shared::{AppConfig, AppEnv, AppError, init_tracing, shutdown_signal};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tower_http::trace::TraceLayer;
use trust_ops::{StorageBuckets, TrustOpsApiDoc, TrustOpsService};
use utoipa::{OpenApi, ToSchema};

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

#[derive(Clone)]
struct AppState {
    db: Option<PgPool>,
    redis_client: Option<redis::Client>,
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
    doc.merge(CatalogApiDoc::openapi());
    doc.merge(MapsApiDoc::openapi());
    doc.merge(OrdersApiDoc::openapi());
    doc.merge(AftercareApiDoc::openapi());
    doc.merge(PartnerApiDoc::openapi());
    doc.merge(PartnerReviewApiDoc::openapi());
    doc.merge(RealtimeApiDoc::openapi());
    doc.merge(LedgerApiDoc::openapi());
    doc.merge(WalletApiDoc::openapi());
    doc.merge(TrustOpsApiDoc::openapi());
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

fn build_object_storage(config: &AppConfig) -> Arc<dyn ObjectStorage> {
    match (
        &config.r2_endpoint,
        &config.r2_access_key_id,
        &config.r2_secret_access_key,
    ) {
        (Some(endpoint), Some(ak), Some(sk)) => Arc::new(R2ObjectStorage::new(endpoint, ak, sk)),
        _ => {
            tracing::warn!(
                "R2_ENDPOINT/credentials belum diisi; memakai LocalMockObjectStorage (khusus dev)"
            );
            Arc::new(LocalMockObjectStorage)
        }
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

fn build_ekyc_provider(config: &AppConfig) -> Arc<dyn EkycProvider> {
    match &config.api_co_id_key {
        Some(key) => match ApiCoIdEkyc::new(key) {
            Ok(client) => Arc::new(client),
            Err(err) => {
                tracing::warn!(error = %err, "gagal menginisialisasi ApiCoIdEkyc, pakai mock");
                Arc::new(LocalMockEkycProvider)
            }
        },
        None => {
            tracing::warn!("API_CO_ID_KEY belum diisi; memakai LocalMockEkycProvider (khusus dev)");
            Arc::new(LocalMockEkycProvider)
        }
    }
}

fn build_maps_provider(config: &AppConfig) -> Arc<dyn MapsProvider> {
    match &config.gmaps_api_key {
        Some(key) => match GoogleMapsClient::new(key) {
            Ok(client) => Arc::new(client),
            Err(err) => {
                tracing::warn!(error = %err, "gagal inisialisasi GoogleMapsClient, pakai mock");
                Arc::new(LocalMockMapsProvider)
            }
        },
        None => {
            tracing::warn!("GMAPS_API_KEY belum diisi; memakai LocalMockMapsProvider (khusus dev)");
            Arc::new(LocalMockMapsProvider)
        }
    }
}

fn build_ai_provider() -> Arc<dyn AiVisionProvider> {
    let gemini = std::env::var("GEMINI_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .and_then(|key| match GeminiFlashLiteClient::new(key) {
            Ok(c) => Some(c),
            Err(err) => {
                tracing::warn!(error = %err, "gagal inisialisasi GeminiFlashLiteClient");
                None
            }
        });
    Arc::new(ResilientAiProvider::new(gemini))
}

struct DomainRouters {
    /// Alamat aplikasi Mintol; butuh semua modul siap.
    mobile: Option<AppApi>,
    identity: Option<Arc<IdentityService>>,
    catalog: Option<Arc<CatalogService>>,
    maps: Option<Arc<MapsProxyService>>,
    orders: Option<Arc<OrdersService>>,
    partner: Option<Arc<PartnerService>>,
    realtime: Option<Arc<RealtimeService>>,
    ledger: Option<Arc<LedgerService>>,
    wallet: Option<Arc<WalletService>>,
    trust_ops: Option<Arc<TrustOpsService>>,
    jwt: JwtKeys,
}

fn build_router(state: Arc<AppState>, domains: DomainRouters) -> Router {
    let mut v1 = Router::new();
    let mut has_v1 = false;
    let mut mobile = None;

    if let Some(api) = domains.mobile {
        v1 = v1.merge(app::v1_router(api.clone()));
        mobile = Some(api);
        has_v1 = true;
    }
    if let Some(svc) = domains.identity {
        v1 = v1.merge(identity::router(svc));
        has_v1 = true;
    }
    if let Some(svc) = domains.catalog {
        v1 = v1.merge(catalog_pricing::router(svc, domains.jwt.clone()));
        has_v1 = true;
    }
    if let Some(svc) = domains.maps {
        v1 = v1.merge(catalog_pricing::maps_router(svc));
        has_v1 = true;
    }
    if let Some(svc) = domains.orders {
        v1 = v1.merge(orders_dispatch::router(svc, domains.jwt.clone()));
        has_v1 = true;
    }
    if let Some(svc) = domains.partner {
        v1 = v1.merge(partner::router(svc, domains.jwt.clone()));
        has_v1 = true;
    }
    if let Some(svc) = domains.realtime {
        v1 = v1.merge(realtime_comms::router(svc, domains.jwt.clone()));
        has_v1 = true;
    }
    if let Some(svc) = domains.ledger {
        v1 = v1
            .merge(ledger_payments::router(svc, domains.jwt.clone()))
            .merge(ledger_payments::wallet_router(
                domains.wallet,
                domains.jwt.clone(),
            ));
        has_v1 = true;
    }
    if let Some(svc) = domains.trust_ops {
        v1 = v1.merge(trust_ops::router(svc, domains.jwt));
        has_v1 = true;
    }

    let mut app = Router::new()
        .route("/health", get(health))
        .route("/health/ready", get(health_ready))
        .route("/openapi.json", get(openapi_json))
        .with_state(state);

    if has_v1 {
        app = app.nest("/v1", v1);
    }
    if let Some(mobile) = mobile {
        app = app
            .merge(app::link_router(mobile.clone()))
            .nest("/app", app::router(mobile));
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

    let (redis_client, redis) = match &config.redis_url {
        Some(url) => match redis::Client::open(url.as_str()) {
            Ok(client) => match redis::aio::ConnectionManager::new(client.clone()).await {
                Ok(manager) => (Some(client), Some(manager)),
                Err(err) => {
                    tracing::warn!(error = %err, "redis connection manager gagal dibuat saat startup");
                    (Some(client), None)
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "format REDIS_URL tidak valid");
                (None, None)
            }
        },
        None => (None, None),
    };

    Ok(AppState {
        db,
        redis_client,
        redis,
    })
}

#[tokio::main]
async fn main() -> Result<(), AppError> {
    let config = AppConfig::from_env()?;
    init_tracing(config.app_env);

    let state = Arc::new(connect_dependencies(&config).await?);
    // Di production lebih baik gagal menyala daripada melayani sebagian fitur saja.
    if config.app_env == AppEnv::Production && (state.db.is_none() || state.redis.is_none()) {
        return Err(AppError::Internal(
            "Postgres dan Redis wajib terhubung sebelum mintol-api melayani production.".to_owned(),
        ));
    }
    if let (Some(pool), Some(phone)) = (&state.db, &config.superadmin_phone) {
        identity::ensure_superadmin(pool, phone).await?;
    }
    let payment = build_payment_provider(&config)?;
    let jwt = build_jwt_keys(&config)?;

    let identity_service = match (&state.db, &state.redis) {
        (Some(pool), Some(redis)) => Some(Arc::new(IdentityService {
            pool: pool.clone(),
            redis: redis.clone(),
            jwt: jwt.clone(),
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

    let storage = build_object_storage(&config);
    let ekyc = build_ekyc_provider(&config);
    let maps_provider = build_maps_provider(&config);

    let catalog_service = state
        .db
        .as_ref()
        .map(|pool| Arc::new(CatalogService { pool: pool.clone() }));

    let orders_service = catalog_service.as_ref().map(|cat| {
        Arc::new(OrdersService {
            pool: cat.pool.clone(),
            catalog: (**cat).clone(),
        })
    });

    let maps_service = match (&state.db, &state.redis) {
        (Some(pool), Some(redis)) => Some(Arc::new(MapsProxyService {
            pool: pool.clone(),
            redis: redis.clone(),
            maps: Arc::clone(&maps_provider),
        })),
        _ => None,
    };

    let partner_service = state.db.as_ref().map(|pool| {
        Arc::new(PartnerService {
            pool: pool.clone(),
            ekyc: Arc::clone(&ekyc),
            storage: Arc::clone(&storage),
            kyc_bucket: config.r2_bucket_kyc.clone(),
            nik_encryption_secret: config.nik_encryption_secret.clone(),
        })
    });

    let realtime_service = match (&state.db, &state.redis_client, &state.redis) {
        (Some(pool), Some(redis_client), Some(redis)) => {
            let hub = RealtimeHub::new(redis_client.clone(), redis.clone());
            drop(hub.spawn_pubsub_listener());
            Some(Arc::new(RealtimeService {
                pool: pool.clone(),
                hub,
                push: push_provider_from_env()?,
            }))
        }
        _ => None,
    };

    let ledger_service = state.db.as_ref().map(|pool| {
        Arc::new(LedgerService {
            pool: pool.clone(),
            payment: Arc::clone(&payment),
        })
    });

    let wallet_service = match &ledger_service {
        Some(ledger) => WalletService::from_config(ledger, config.doku.as_ref())?.map(Arc::new),
        None => None,
    };

    let trust_ops_service = state.db.as_ref().map(|pool| {
        Arc::new(TrustOpsService {
            pool: pool.clone(),
            storage: Arc::clone(&storage),
            ai: build_ai_provider(),
            buckets: StorageBuckets {
                kyc_bucket: config.r2_bucket_kyc.clone(),
                media_bucket: config.r2_bucket_media.clone(),
            },
        })
    });

    let mobile = match (
        &identity_service,
        &orders_service,
        &realtime_service,
        &ledger_service,
        &trust_ops_service,
        &partner_service,
    ) {
        (
            Some(identity),
            Some(orders),
            Some(realtime),
            Some(ledger),
            Some(trust_ops),
            Some(partner),
        ) => Some(AppApi {
            partner: Arc::clone(partner),
            identity: Arc::clone(identity),
            orders: Arc::clone(orders),
            ledger: Arc::clone(ledger),
            wallet: wallet_service.clone(),
            trust_ops: Arc::clone(trust_ops),
            realtime: Arc::clone(realtime),
            maps: Arc::new(OpenMapsClient::from_env()?),
            links: Arc::new(Links::new(&config.otp_pepper)),
            config: Arc::new(PublicConfig::from_env(wallet_service.is_some())),
        }),
        _ => None,
    };

    let app = build_router(
        state,
        DomainRouters {
            mobile,
            identity: identity_service,
            catalog: catalog_service,
            maps: maps_service,
            orders: orders_service,
            partner: partner_service,
            realtime: realtime_service,
            ledger: ledger_service,
            wallet: wallet_service,
            trust_ops: trust_ops_service,
            jwt,
        },
    );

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

    fn empty_domains() -> DomainRouters {
        DomainRouters {
            mobile: None,
            identity: None,
            catalog: None,
            maps: None,
            orders: None,
            partner: None,
            realtime: None,
            ledger: None,
            wallet: None,
            trust_ops: None,
            jwt: JwtKeys::generate_ephemeral().unwrap(),
        }
    }

    #[tokio::test]
    async fn health_endpoint_returns_ok() {
        let state = Arc::new(AppState {
            db: None,
            redis_client: None,
            redis: None,
        });
        let app = build_router(state, empty_domains());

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
            redis_client: None,
            redis: None,
        });
        let app = build_router(state, empty_domains());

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
    async fn openapi_endpoint_includes_all_v1_paths() {
        let state = Arc::new(AppState {
            db: None,
            redis_client: None,
            redis: None,
        });
        let app = build_router(state, empty_domains());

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
        assert!(text.contains("/v1/catalog/services"));
        assert!(text.contains("/v1/customer/quote"));
        assert!(text.contains("/v1/uploads/presign"));
        assert!(text.contains("/v1/config"));
        assert!(text.contains("/v1/mitra/registration"));
        assert!(text.contains("/v1/mitra/work/payout-account"));
        assert!(text.contains("/v1/maps/search"));
        assert!(text.contains("/v1/maps/reverse"));
        assert!(text.contains("/v1/maps/route"));
        assert!(text.contains("/v1/customer/orders"));
        assert!(text.contains("/v1/mitra/offers/{id}/accept"));
        assert!(text.contains("/v1/orders/{id}/messages"));
        assert!(text.contains("/v1/orders/{id}/location"));
        assert!(text.contains("/v1/notifications"));
        assert!(text.contains("/v1/customer/orders/{id}/pay"));
        assert!(text.contains("/v1/webhooks/doku"));
        assert!(text.contains("/v1/mitra/wallet"));
        assert!(text.contains("/v1/admin/reconciliation"));
        assert!(text.contains("/v1/customer/diagnosis"));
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
