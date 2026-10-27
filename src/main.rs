//! Taskitty global data service entry point: process configuration, static
//! client serving, and route wiring. Handlers live in their own modules —
//! `auth` (accounts/JWT), `documents`, `snapshot`, `public_boards` (publishing
//! plus the `/` link-preview page) and `workspaces` (lifecycle, sharing,
//! uploads, attachments).

use std::{env, net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, Method, header},
    middleware::Next,
    response::IntoResponse,
    routing::{delete, get, get_service, post, put},
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use tracing::info;

mod auth;
mod documents;
mod error;
mod public_boards;
mod snapshot;
mod storage;
mod web;
mod workspaces;

/// A 100 MiB SQLite snapshot grows to about 133.4 MiB in base64, plus its JSON
/// envelope. Axum's default JSON limit is only 2 MiB, which would reject large
/// but otherwise valid Taskitty workspaces before `decode_snapshot` can apply
/// the intentional decoded-size ceiling below.
const MAX_SNAPSHOT_BYTES: usize = 100 * 1024 * 1024;
const MAX_WORKSPACE_JSON_BYTES: usize = 140 * 1024 * 1024;
const WORKSPACE_UPLOAD_CHUNK_BYTES: usize = 1024 * 1024;
/// Shared-board responses include only compact, previewable task images so a
/// single old attachment cannot make Android's board cache unbounded.
const MAX_SHARED_TASK_IMAGE_BYTES: usize = 3 * 1024 * 1024;
/// A single managed attachment object is deliberately capped below the
/// snapshot limit. Large binaries should be linked, not used to exhaust a
/// shared workspace's volume or mobile cache.
const MAX_SHARED_ASSET_BYTES: usize = 50 * 1024 * 1024;

#[derive(Clone)]
struct AppState {
    db: PgPool,
    jwt_secret: Arc<String>,
    /// Legacy filesystem root. Kept only as a read fallback for objects not yet
    /// migrated into MinIO; new writes always go to the object store.
    asset_root: Arc<PathBuf>,
    object_store: Arc<storage::ObjectStore>,
    registration_enabled: bool,
}

async fn health() -> Json<Value> {
    Json(json!({"status":"ok"}))
}

/// Public, unauthenticated service settings. The browser console reads this
/// before sign-in to decide whether the "Create account" button is offered; it
/// intentionally exposes no secrets or per-user data.
#[derive(Serialize)]
struct PublicSettings {
    registration_enabled: bool,
}
async fn public_settings(State(state): State<AppState>) -> Json<PublicSettings> {
    Json(PublicSettings {
        registration_enabled: state.registration_enabled,
    })
}

/// Authenticated routes already validate the JWT signature in their handler.
/// This shared middleware additionally checks the persisted session version so
/// a password reset revokes every older token across all service replicas.
async fn session_version_middleware(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> axum::response::Response {
    if request.headers().get(header::AUTHORIZATION).is_none() {
        return next.run(request).await;
    }
    let claims = match auth::authenticated(request.headers(), &state.jwt_secret) {
        Ok(claims) => claims,
        Err(error) => return error.into_response(),
    };
    let version: Option<i64> = match sqlx::query_scalar("SELECT session_version FROM app_user WHERE id=$1")
        .bind(claims.sub)
        .fetch_optional(&state.db)
        .await
    {
        Ok(version) => version,
        Err(_) => return error::ApiError(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "could not validate session".into()).into_response(),
    };
    if version != Some(claims.session_version) {
        return error::ApiError(axum::http::StatusCode::UNAUTHORIZED, "invalid or expired bearer token".into()).into_response();
    }
    next.run(request).await
}

/// Reads a boolean opt-in environment variable: `1`, `true`, `yes`, or `on`
/// (case-insensitive) enable it; anything else, or unset, leaves it off.
fn env_flag(name: &str) -> bool {
    matches!(
        env::var(name).unwrap_or_default().trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let database_url = env::var("DATABASE_URL").expect("DATABASE_URL is required");
    let jwt_secret = env::var("JWT_SECRET")
        .ok()
        .filter(|s| s.len() >= 32)
        .expect("JWT_SECRET must be at least 32 bytes");
    let db = PgPoolOptions::new()
        .max_connections(10)
        .connect(&database_url)
        .await
        .expect("could not connect to PostgreSQL");
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("database migration failed");
    let mut args = env::args().skip(1);
    if let Some(command) = args.next() {
        match command.as_str() {
            "reset-password" => {
                let email = args
                    .next()
                    .expect("usage: global-data-service reset-password EMAIL");
                if args.next().is_some() {
                    panic!("usage: global-data-service reset-password EMAIL");
                }
                auth::accounts::reset_password_from_stdin(&db, &email)
                    .await
                    .unwrap_or_else(|error| panic!("password reset failed: {error}"));
                println!("Password reset completed.");
            }
            "migrate-assets-to-minio" => {
                // Optional argument overrides the legacy volume location.
                let root = args.next().map(PathBuf::from).or_else(|| env::var("TASKITTY_ASSET_ROOT").ok().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("/var/lib/global-data-service/assets"));
                if args.next().is_some() {
                    panic!("usage: global-data-service migrate-assets-to-minio [LEGACY_ROOT]");
                }
                let store = storage::ObjectStore::new(&storage::ObjectStoreConfig::from_env().expect("MinIO configuration is required (see .env.example)"));
                storage::run_asset_migration(&store, &db, &root)
                    .await
                    .unwrap_or_else(|error| panic!("asset migration failed: {error}"));
            }
            "reconcile-assets" => {
                let delete_orphans = args.next().map(|flag| flag == "--delete-orphans").unwrap_or(false);
                if args.next().is_some() {
                    panic!("usage: global-data-service reconcile-assets [--delete-orphans]");
                }
                let store = storage::ObjectStore::new(&storage::ObjectStoreConfig::from_env().expect("MinIO configuration is required (see .env.example)"));
                storage::run_reconciliation(&store, &db, delete_orphans)
                    .await
                    .unwrap_or_else(|error| panic!("asset reconciliation failed: {error}"));
            }
            other => panic!("unknown command {other:?}; use reset-password EMAIL | migrate-assets-to-minio [LEGACY_ROOT] | reconcile-assets [--delete-orphans]"),
        }
        return;
    }
    let origins: Vec<HeaderValue> = env::var("ALLOWED_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let cors = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        .allow_origin(origins);
    let asset_root = PathBuf::from(
        env::var("TASKITTY_ASSET_ROOT")
            .unwrap_or_else(|_| "/var/lib/global-data-service/assets".into()),
    );
    std::fs::create_dir_all(&asset_root).unwrap_or_else(|error| {
        panic!(
            "could not create attachment storage {}: {error}",
            asset_root.display()
        )
    });
    // Self-service account creation is opt-in and defaults to off so a fresh
    // install does not expose open sign-up. Enable it (ALLOW_REGISTRATION=true)
    // to create the first/owner account, then disable it again and redeploy.
    let registration_enabled = env_flag("ALLOW_REGISTRATION");
    // Search-engine indexing is opt-in as well: by default every response
    // carries `X-Robots-Tag: noindex, nofollow` and `/robots.txt` disallows
    // all paths, so private consoles and shared links stay out of indexes.
    let search_indexing_allowed = env_flag("ALLOW_SEARCH_INDEXING");
    // Attachment bytes live in a private MinIO bucket. The service talks to it
    // over the internal endpoint; browsers only ever see short-lived presigned
    // URLs minted against the public endpoint, so credentials stay server-side.
    let object_store_config = storage::ObjectStoreConfig::from_env()
        .expect("MinIO configuration is required (MINIO_ENDPOINT, MINIO_PUBLIC_ENDPOINT, MINIO_ACCESS_KEY, MINIO_SECRET_KEY)");
    let object_store = storage::ObjectStore::new(&object_store_config);
    object_store
        .ensure_bucket()
        .await
        .expect("could not prepare MinIO bucket");

    let state = AppState {
        db,
        jwt_secret: Arc::new(jwt_secret),
        asset_root: Arc::new(asset_root),
        object_store,
        registration_enabled,
    };

    let app = Router::new()
        .route("/", get(public_boards::index_page::index_page))
        .route(
            "/backstage",
            get_service(ServeFile::new(format!("{}/index.html", web::CLIENT_ROOT))),
        )
        .nest_service(
            "/assets",
            ServeDir::new(format!("{}/assets", web::CLIENT_ROOT)),
        )
        // Vite copies files from `web/public` to the dist root. Serve those
        // root paths too (`/favicon.png`, `/taskitty.png`, and the shared CSS);
        // without this fallback, their HTML metadata points at 404s in prod.
        .fallback_service(ServeDir::new(web::CLIENT_ROOT))
        .route("/robots.txt", get(move || web::robots_response(search_indexing_allowed)))
        .route("/health", get(health))
        .route("/v1/settings", get(public_settings))
        .route("/v1/public/boards", get(public_boards::list_public_boards))
        .route(
            "/v1/public/boards/{public_id}",
            get(public_boards::public_board),
        )
        .route("/v1/auth/register", post(auth::accounts::register))
        .route("/v1/auth/login", post(auth::accounts::login))
        .route(
            "/v1/documents",
            post(documents::create_document).get(documents::list_documents),
        )
        .route(
            "/v1/documents/{id}",
            put(documents::replace_document).delete(documents::delete_document),
        )
        .route(
            "/v1/workspaces",
            post(workspaces::create_workspace)
                .get(workspaces::list_workspaces)
                .layer(DefaultBodyLimit::max(MAX_WORKSPACE_JSON_BYTES)),
        )
        .route(
            "/v1/workspaces/{id}/snapshot",
            get(workspaces::get_workspace_snapshot)
                .put(workspaces::replace_workspace_snapshot)
                .layer(DefaultBodyLimit::max(MAX_WORKSPACE_JSON_BYTES)),
        )
        .route("/v1/workspaces/{id}", delete(workspaces::delete_workspace))
        .route(
            "/v1/shared-workspaces/{id}/boards",
            get(workspaces::shared::shared_workspace_boards),
        )
        .route(
            "/v1/shared-workspaces/{id}/boards/{board_id}",
            get(workspaces::shared::shared_workspace_board),
        )
        .route(
            "/v1/shared-workspaces/{id}/boards/{board_id}/layout",
            get(workspaces::board_api::shared_board_layout),
        )
        .route(
            "/v1/shared-workspaces/{id}/lists/{list_id}/tasks",
            get(workspaces::board_api::shared_list_task_page),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks",
            post(workspaces::shared::create_shared_workspace_task),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks/{task_id}",
            get(workspaces::shared::shared_workspace_task)
                .patch(workspaces::shared::edit_shared_workspace_task),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks/{task_id}/comments",
            get(workspaces::shared::shared_workspace_task_comments)
                .post(workspaces::shared::create_shared_workspace_task_comment),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks/{task_id}/attachments",
            get(workspaces::attachments::list_task_attachments)
                .post(workspaces::attachments::attach_task_asset),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks/{task_id}/attachments/{attachment_id}",
            get(workspaces::attachments::download_task_attachment)
                .delete(workspaces::attachments::detach_task_asset),
        )
        .route(
            "/v1/shared-workspaces/{id}/assets",
            get(workspaces::assets::list_shared_workspace_assets),
        )
        .route(
            "/v1/shared-workspaces/{id}/assets/{hash}",
            get(workspaces::assets::get_shared_workspace_asset)
                .put(workspaces::assets::put_shared_workspace_asset)
                .layer(DefaultBodyLimit::max(MAX_SHARED_ASSET_BYTES)),
        )
        .route(
            "/v1/shared-workspaces/{id}/assets/presign",
            post(workspaces::attachments::presign_workspace_asset),
        )
        .route(
            "/v1/shared-workspaces/{id}/assets/confirm",
            post(workspaces::attachments::confirm_workspace_asset),
        )
        .route(
            "/v1/shared-workspaces/{id}/assets/{hash}/download-url",
            get(workspaces::attachments::workspace_asset_download_url),
        )
        .route(
            "/v1/workspace-uploads",
            post(workspaces::uploads::start_workspace_upload),
        )
        .route(
            "/v1/workspace-uploads/{id}/chunks/{index}",
            put(workspaces::uploads::upload_workspace_chunk)
                .layer(DefaultBodyLimit::max(WORKSPACE_UPLOAD_CHUNK_BYTES)),
        )
        .route(
            "/v1/workspace-uploads/{id}/assets/{hash}",
            put(workspaces::uploads::put_workspace_upload_asset)
                .layer(DefaultBodyLimit::max(MAX_SHARED_ASSET_BYTES)),
        )
        .route(
            "/v1/workspace-uploads/{id}/complete",
            post(workspaces::uploads::complete_workspace_upload),
        )
        .route(
            "/v1/workspaces/{id}/members",
            get(workspaces::members::list_workspace_members)
                .post(workspaces::members::add_workspace_member),
        )
        .route(
            "/v1/workspaces/{id}/public-boards",
            get(public_boards::list_public_board_settings)
                .put(public_boards::save_public_board_settings),
        )
        .route(
            "/v1/workspaces/{id}/members/{user_id}",
            put(workspaces::members::change_workspace_member_role)
                .delete(workspaces::members::remove_workspace_member),
        )
        .layer(axum::middleware::from_fn_with_state(state.clone(), session_version_middleware))
        .layer(cors);
    let app = if search_indexing_allowed {
        app
    } else {
        app.layer(axum::middleware::from_fn(web::no_index_middleware))
    };
    let app = app.layer(TraceLayer::new_for_http()).with_state(state);
    let address = SocketAddr::from(([0, 0, 0, 0], 8080));
    info!(%address, "Global Data Service listening");
    axum::serve(
        tokio::net::TcpListener::bind(address)
            .await
            .expect("could not bind socket"),
        app,
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
    .expect("server failed");
}
