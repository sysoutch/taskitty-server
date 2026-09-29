use std::{
    collections::{HashMap, HashSet},
    env,
    io::Read,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration as StdDuration, Instant},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse},
    routing::{get, get_service, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{Duration, Utc};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use tracing::info;
use uuid::Uuid;

mod web;
mod board_api;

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
    login_failures: Arc<Mutex<HashMap<String, LoginFailures>>>,
    asset_root: Arc<PathBuf>,
    registration_enabled: bool,
}
struct LoginFailures {
    first: Instant,
    count: u8,
}
#[derive(Deserialize)]
struct Register {
    email: String,
    password: String,
}
#[derive(Deserialize)]
struct Login {
    email: String,
    password: String,
}
#[derive(Deserialize)]
struct NewDocument {
    collection: String,
    data: Value,
}
#[derive(Deserialize)]
struct ReplaceDocument {
    data: Value,
}
#[derive(Deserialize)]
struct CreateWorkspace {
    name: String,
    snapshot_base64: String,
}
#[derive(Deserialize)]
struct ReplaceWorkspaceSnapshot {
    expected_revision: i64,
    snapshot_base64: String,
    #[serde(default)]
    force: bool,
}
/// A field-level Android edit. Only supplied fields are changed, which lets a
/// client retry safely when a concurrent edit touched different fields.
#[derive(Deserialize)]
struct SharedTaskPatch {
    expected_revision: i64,
    name: Option<String>,
    description: Option<String>,
    done: Option<bool>,
    doing: Option<bool>,
    on_hold: Option<bool>,
    due: Option<String>,
}
#[derive(Deserialize)]
struct SharedTaskCreate {
    expected_revision: i64,
    list_id: i64,
    name: String,
}
#[derive(Deserialize)]
struct SharedCommentCreate {
    expected_revision: i64,
    message: String,
}
#[derive(Deserialize)]
struct StartWorkspaceUpload {
    name: Option<String>,
    workspace_id: Option<Uuid>,
    expected_revision: Option<i64>,
    total_bytes: i64,
}
#[derive(Serialize)]
struct WorkspaceUploadSession {
    id: Uuid,
    chunk_bytes: usize,
}
#[derive(Deserialize)]
struct AddWorkspaceMember {
    email: String,
    role: String,
}
#[derive(Deserialize)]
struct ChangeWorkspaceMemberRole {
    role: String,
}
#[derive(Serialize)]
struct TokenResponse {
    token: String,
}
#[derive(Serialize, sqlx::FromRow)]
struct Document {
    id: Uuid,
    collection: String,
    data: Value,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
}
#[derive(Serialize, sqlx::FromRow)]
struct WorkspaceSummary {
    id: Uuid,
    name: String,
    revision: i64,
    role: String,
    owner_id: Uuid,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
}
#[derive(Serialize, sqlx::FromRow)]
struct WorkspaceMember {
    user_id: Uuid,
    email: String,
    role: String,
}
#[derive(Serialize)]
struct WorkspaceSnapshot {
    id: Uuid,
    name: String,
    revision: i64,
    snapshot_base64: String,
}
#[derive(Serialize)]
struct SharedBoard {
    id: i64,
    name: String,
}
#[derive(Clone, Serialize, sqlx::FromRow)]
struct PublicBoard {
    public_id: Uuid,
    workspace_id: Uuid,
    board_id: i64,
    public_label: String,
    hidden_list_ids: Value,
    show_descriptions: bool,
    show_tags: bool,
    show_images: bool,
    show_due_dates: bool,
}
#[derive(Serialize)]
struct PublicBoardSummary {
    public_id: Uuid,
    name: String,
    workspace_name: String,
}
#[derive(Deserialize)]
struct PublicBoardUpdate {
    board_id: i64,
    published: bool,
    #[serde(default)]
    public_label: String,
    #[serde(default)]
    hidden_list_ids: Vec<i64>,
    #[serde(default = "default_true")]
    show_descriptions: bool,
    #[serde(default = "default_true")]
    show_tags: bool,
    #[serde(default)]
    show_images: bool,
    #[serde(default = "default_true")]
    show_due_dates: bool,
}
fn default_true() -> bool {
    true
}
#[derive(Serialize, sqlx::FromRow)]
struct SharedAsset {
    sha256: String,
    byte_len: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Claims {
    sub: Uuid,
    role: String,
    exp: usize,
}

type ApiResult<T> = Result<T, ApiError>;
#[derive(Debug)]
struct ApiError(StatusCode, String);
impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message.into())
}
fn forbidden(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, message.into())
}
fn validate_workspace_name(name: &str) -> ApiResult<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(bad("workspace name must be 1 to 120 characters"));
    }
    Ok(name)
}
fn validate_member_role(role: &str) -> ApiResult<&'static str> {
    match role.trim().to_ascii_lowercase().as_str() {
        "editor" => Ok("editor"),
        "viewer" => Ok("viewer"),
        "owner" => Err(bad(
            "owner role cannot be granted through membership editing",
        )),
        _ => Err(bad("member role must be editor or viewer")),
    }
}
fn decode_snapshot(encoded: &str) -> ApiResult<Vec<u8>> {
    let snapshot = BASE64
        .decode(encoded.trim())
        .map_err(|_| bad("snapshot_base64 is not valid base64"))?;
    // This ceiling prevents a single JSON request from exhausting the service.
    // It still leaves room for substantial Taskitty SQLite workspaces.
    if snapshot.is_empty() || snapshot.len() > MAX_SNAPSHOT_BYTES {
        return Err(bad("snapshot must be between 1 byte and 100 MiB"));
    }
    Ok(snapshot)
}

/// Extracts content-addressed attachment keys from a proposed SQLite snapshot.
/// A managed key is a promise that the matching object is already present in
/// this workspace's server manifest; accepting the snapshot without checking
/// that promise would make its attachments unreadable after another client
/// pulls it.
fn snapshot_managed_asset_hashes(snapshot: &[u8]) -> ApiResult<HashSet<String>> {
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-snapshot-assets-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not inspect workspace attachments".into(),
        )
    })?;
    let result = (|| -> Result<HashSet<String>, rusqlite::Error> {
        let sqlite = rusqlite::Connection::open(&temporary)?;
        let keys: Vec<String> = sqlite
            .prepare("SELECT COALESCE(filePath,'') FROM attachment WHERE file IS NULL AND filePath LIKE 'taskitty-assets/%'")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut hashes = HashSet::with_capacity(keys.len());
        for key in keys {
            let hash = key
                .strip_prefix("taskitty-assets/")
                .ok_or(rusqlite::Error::InvalidQuery)?;
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            hashes.insert(hash.to_string());
        }
        Ok(hashes)
    })();
    let _ = std::fs::remove_file(&temporary);
    result.map_err(|_| bad("workspace snapshot has invalid managed attachment keys"))
}

async fn validate_snapshot_assets(
    db: &PgPool,
    workspace_id: Uuid,
    snapshot: &[u8],
) -> ApiResult<()> {
    for hash in snapshot_managed_asset_hashes(snapshot)? {
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM shared_workspace_asset WHERE workspace_id=$1 AND sha256=$2)",
        )
        .bind(workspace_id)
        .bind(&hash)
        .fetch_one(db)
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not verify workspace attachment manifest".into()))?;
        if !present {
            return Err(bad(
                "workspace snapshot references an attachment that has not been uploaded",
            ));
        }
    }
    Ok(())
}
fn normalized_asset_hash(value: &str) -> ApiResult<&str> {
    let value = value.trim();
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(bad("asset hash must be a lowercase SHA-256 hex digest"));
    }
    Ok(value)
}
fn asset_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn asset_path(root: &std::path::Path, workspace_id: Uuid, hash: &str) -> PathBuf {
    // `hash` is validated before this function is reached, so no user input can
    // influence a filesystem component other than a UUID or canonical digest.
    root.join(workspace_id.to_string()).join(hash)
}
fn upload_asset_path(root: &std::path::Path, upload_id: Uuid, hash: &str) -> PathBuf {
    root.join(".staging").join(upload_id.to_string()).join(hash)
}
async fn workspace_role(db: &PgPool, workspace_id: Uuid, user_id: Uuid) -> ApiResult<String> {
    sqlx::query_scalar(
        "SELECT role FROM shared_workspace_member WHERE workspace_id=$1 AND user_id=$2",
    )
    .bind(workspace_id)
    .bind(user_id)
    .fetch_optional(db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not load workspace membership".into(),
        )
    })?
    .ok_or_else(|| forbidden("you are not a member of this workspace"))
}
async fn require_workspace_owner(db: &PgPool, workspace_id: Uuid, user_id: Uuid) -> ApiResult<()> {
    if workspace_role(db, workspace_id, user_id).await? == "owner" {
        Ok(())
    } else {
        Err(forbidden("only a workspace owner can manage members"))
    }
}

/// Lists attachment objects that were safely uploaded for this workspace. The
/// manifest is intentionally separate from the SQLite snapshot until clients
/// implement manifest-aware snapshot commits; that rollout avoids deleting or
/// treating legacy embedded BLOBs as external objects prematurely.
async fn list_shared_workspace_assets(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<SharedAsset>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let assets = sqlx::query_as::<_, SharedAsset>(
        "SELECT sha256,byte_len FROM shared_workspace_asset WHERE workspace_id=$1 ORDER BY created_at,sha256",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load workspace asset manifest".into()))?;
    Ok(Json(assets))
}

/// Stores one verified content-addressed attachment in the persistent service
/// volume. An editor may preflight missing objects before committing a future
/// filesystem-backed snapshot; a viewer can only download objects already in
/// the manifest.
async fn put_shared_workspace_asset(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, hash)): Path<(Uuid, String)>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<SharedAsset>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot upload workspace attachments"));
    }
    let hash = normalized_asset_hash(&hash)?;
    if body.is_empty() || body.len() > MAX_SHARED_ASSET_BYTES {
        return Err(bad("attachment must be between 1 byte and 50 MiB"));
    }
    if asset_hash(&body) != hash {
        return Err(bad("attachment bytes do not match the SHA-256 path"));
    }
    let directory = state.asset_root.join(id.to_string());
    std::fs::create_dir_all(&directory).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create workspace attachment directory".into(),
        )
    })?;
    let path = asset_path(&state.asset_root, id, hash);
    if path.exists() {
        let bytes = std::fs::read(&path).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read existing workspace attachment".into(),
            )
        })?;
        if asset_hash(&bytes) != hash {
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "stored workspace attachment failed its integrity check".into(),
            ));
        }
    } else {
        let temporary = directory.join(format!(".{hash}.{}.uploading", Uuid::new_v4()));
        std::fs::write(&temporary, &body).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not write workspace attachment".into(),
            )
        })?;
        // Same-volume rename makes a finished object appear atomically. If a
        // concurrent uploader won the race, verify that canonical object and
        // discard our temporary file rather than replacing it.
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            if !path.exists() {
                return Err(ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("could not finalize workspace attachment: {error}"),
                ));
            }
        }
    }
    let asset = SharedAsset {
        sha256: hash.to_string(),
        byte_len: body.len() as i64,
    };
    sqlx::query("INSERT INTO shared_workspace_asset (workspace_id,sha256,byte_len) VALUES ($1,$2,$3) ON CONFLICT (workspace_id,sha256) DO NOTHING")
        .bind(id).bind(&asset.sha256).bind(asset.byte_len).execute(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save workspace attachment manifest".into()))?;
    Ok((StatusCode::CREATED, Json(asset)))
}

/// Stages an object for a new workspace upload. It is not visible through the
/// workspace manifest and cannot be read by another member; completion moves
/// only the hashes referenced by the submitted snapshot into the new workspace.
async fn put_workspace_upload_asset(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((upload_id, hash)): Path<(Uuid, String)>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let hash = normalized_asset_hash(&hash)?;
    if body.is_empty() || body.len() > MAX_SHARED_ASSET_BYTES {
        return Err(bad("attachment must be between 1 byte and 50 MiB"));
    }
    if asset_hash(&body) != hash {
        return Err(bad("attachment bytes do not match the SHA-256 path"));
    }
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM shared_workspace_upload WHERE id=$1")
            .bind(upload_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load workspace upload".into(),
                )
            })?;
    if owner != Some(user.sub) {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace upload not found".into(),
        ));
    }
    let path = upload_asset_path(&state.asset_root, upload_id, hash);
    let directory = path.parent().ok_or_else(|| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not prepare attachment staging".into(),
        )
    })?;
    std::fs::create_dir_all(directory).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create attachment staging".into(),
        )
    })?;
    if path.exists() {
        let existing = std::fs::read(&path).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read staged attachment".into(),
            )
        })?;
        if asset_hash(&existing) != hash {
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "staged attachment failed its integrity check".into(),
            ));
        }
    } else {
        let temporary = directory.join(format!(".{hash}.{}.uploading", Uuid::new_v4()));
        std::fs::write(&temporary, &body).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not stage workspace attachment".into(),
            )
        })?;
        std::fs::rename(&temporary, &path).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not finalize staged attachment".into(),
            )
        })?;
    }
    sqlx::query("INSERT INTO shared_workspace_upload_asset (upload_id,sha256,byte_len) VALUES ($1,$2,$3) ON CONFLICT (upload_id,sha256) DO NOTHING")
        .bind(upload_id).bind(hash).bind(body.len() as i64).execute(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save staged attachment manifest".into()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_shared_workspace_asset(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, hash)): Path<(Uuid, String)>,
) -> ApiResult<axum::response::Response> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let hash = normalized_asset_hash(&hash)?;
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT byte_len FROM shared_workspace_asset WHERE workspace_id=$1 AND sha256=$2",
    )
    .bind(id)
    .bind(hash)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not load workspace attachment manifest".into(),
        )
    })?;
    if exists.is_none() {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace attachment not found".into(),
        ));
    }
    let bytes = std::fs::read(asset_path(&state.asset_root, id, hash)).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "workspace attachment is missing from storage".into(),
        )
    })?;
    if asset_hash(&bytes) != hash {
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "stored workspace attachment failed its integrity check".into(),
        ));
    }
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            ),
        ],
        bytes,
    )
        .into_response())
}
fn token_for(id: Uuid, role: String, secret: &str) -> ApiResult<String> {
    let exp = (Utc::now() + Duration::hours(12)).timestamp() as usize;
    encode(
        &Header::default(),
        &Claims { sub: id, role, exp },
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create token".into(),
        )
    })
}
fn authenticated(headers: &HeaderMap, secret: &str) -> ApiResult<Claims> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiError(
            StatusCode::UNAUTHORIZED,
            "missing bearer token".into(),
        ))?;
    decode::<Claims>(
        raw,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    )
    .map(|d| d.claims)
    .map_err(|_| {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid or expired bearer token".into(),
        )
    })
}
fn validate_credentials(email: &str, password: &str) -> ApiResult<()> {
    if !email.contains('@') || email.len() > 320 {
        return Err(bad("a valid email is required"));
    }
    if password.len() < 12 {
        return Err(bad("password must be at least 12 characters"));
    }
    Ok(())
}

const LOGIN_FAILURE_WINDOW: StdDuration = StdDuration::from_secs(5 * 60);
const MAX_LOGIN_FAILURES: u8 = 8;

fn login_allowed(state: &AppState, email: &str) -> bool {
    let mut failures = state
        .login_failures
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    failures.retain(|_, entry| entry.first.elapsed() < LOGIN_FAILURE_WINDOW);
    failures
        .get(email)
        .is_none_or(|entry| entry.count < MAX_LOGIN_FAILURES)
}

fn record_login_failure(state: &AppState, email: String) {
    let mut failures = state
        .login_failures
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = failures.entry(email).or_insert(LoginFailures {
        first: Instant::now(),
        count: 0,
    });
    if entry.first.elapsed() >= LOGIN_FAILURE_WINDOW {
        entry.first = Instant::now();
        entry.count = 0;
    }
    entry.count = entry.count.saturating_add(1);
}

fn clear_login_failures(state: &AppState, email: &str) {
    state
        .login_failures
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(email);
}

fn password_hash(password: &str) -> ApiResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not hash password".into(),
            )
        })
        .map(|hash| hash.serialize().to_string())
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
async fn list_public_board_settings(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<PublicBoard>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    require_workspace_owner(&state.db, id, user.sub).await?;
    let boards = sqlx::query_as::<_, PublicBoard>("SELECT public_id,workspace_id,board_id,public_label,hidden_list_ids,show_descriptions,show_tags,show_images,show_due_dates FROM shared_public_board WHERE workspace_id=$1 ORDER BY created_at")
        .bind(id).fetch_all(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load public board settings".into()))?;
    Ok(Json(boards))
}

/// Publishing is configured against the current workspace snapshot. Reject
/// stale board/list IDs so a later snapshot upload cannot expose a different
/// board by accident.
async fn validate_public_board_settings(
    db: &PgPool,
    workspace_id: Uuid,
    board_id: i64,
    hidden_list_ids: &[i64],
) -> ApiResult<()> {
    if hidden_list_ids.len() > 200 || hidden_list_ids.iter().any(|id| *id < 1) {
        return Err(bad("hidden list ids are invalid"));
    }
    let mut distinct = hidden_list_ids.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() != hidden_list_ids.len() {
        return Err(bad("hidden list ids must not contain duplicates"));
    }
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(workspace_id)
        .fetch_optional(db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load shared workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-public-config-{workspace_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not inspect shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<HashSet<i64>, rusqlite::Error> {
        let sqlite = rusqlite::Connection::open(&temporary)?;
        let board_exists: bool = sqlite.query_row(
            "SELECT EXISTS(SELECT 1 FROM board WHERE id=?1 AND deleted=0)",
            [board_id],
            |row| row.get(0),
        )?;
        if !board_exists {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        sqlite
            .prepare("SELECT id FROM list WHERE board_id=?1 AND deleted=0")?
            .query_map([board_id], |row| row.get::<_, i64>(0))?
            .collect()
    })();
    let _ = std::fs::remove_file(&temporary);
    let list_ids = result.map_err(|error| match error {
        rusqlite::Error::QueryReturnedNoRows => {
            bad("board does not exist in the current workspace snapshot")
        }
        _ => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not inspect shared workspace board".into(),
        ),
    })?;
    if hidden_list_ids.iter().any(|id| !list_ids.contains(id)) {
        return Err(bad("a hidden list does not belong to the selected board"));
    }
    Ok(())
}

async fn save_public_board_settings(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<PublicBoardUpdate>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    require_workspace_owner(&state.db, id, user.sub).await?;
    if input.board_id < 1 || input.public_label.trim().len() > 120 {
        return Err(bad("public board settings are invalid"));
    }
    if !input.published {
        sqlx::query("DELETE FROM shared_public_board WHERE workspace_id=$1 AND board_id=$2")
            .bind(id)
            .bind(input.board_id)
            .execute(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not unpublish board".into(),
                )
            })?;
        return Ok(Json(json!({"published":false})));
    }
    validate_public_board_settings(&state.db, id, input.board_id, &input.hidden_list_ids).await?;
    let public_id = Uuid::new_v4();
    let hidden = serde_json::to_value(input.hidden_list_ids)
        .map_err(|_| bad("hidden list ids are invalid"))?;
    let saved: PublicBoard = sqlx::query_as("INSERT INTO shared_public_board (public_id,workspace_id,board_id,public_label,hidden_list_ids,show_descriptions,show_tags,show_images,show_due_dates) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (workspace_id,board_id) DO UPDATE SET public_label=EXCLUDED.public_label,hidden_list_ids=EXCLUDED.hidden_list_ids,show_descriptions=EXCLUDED.show_descriptions,show_tags=EXCLUDED.show_tags,show_images=EXCLUDED.show_images,show_due_dates=EXCLUDED.show_due_dates,updated_at=now() RETURNING public_id,workspace_id,board_id,public_label,hidden_list_ids,show_descriptions,show_tags,show_images,show_due_dates")
        .bind(public_id).bind(id).bind(input.board_id).bind(input.public_label.trim()).bind(hidden).bind(input.show_descriptions).bind(input.show_tags).bind(input.show_images).bind(input.show_due_dates).fetch_one(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save public board settings".into()))?;
    Ok(Json(serde_json::to_value(saved).unwrap_or_default()))
}

fn redact_public_board_graph(mut graph: Value, board: &PublicBoard) -> Value {
    let hidden: HashSet<i64> =
        serde_json::from_value(board.hidden_list_ids.clone()).unwrap_or_default();
    if let Some(lists) = graph.get_mut("lists").and_then(Value::as_array_mut) {
        lists.retain(|list| {
            !list
                .get("id")
                .and_then(Value::as_i64)
                .is_some_and(|id| hidden.contains(&id))
        });
        for list in lists {
            if let Some(list) = list.as_object_mut() {
                list.remove("id");
            }
            if let Some(tasks) = list.get_mut("tasks").and_then(Value::as_array_mut) {
                for task in tasks {
                    if let Some(task) = task.as_object_mut() {
                        task.remove("id");
                        task.remove("comment_count");
                        if !board.show_descriptions {
                            task.remove("description");
                        }
                        if !board.show_tags {
                            task.remove("tags");
                        }
                        if !board.show_images {
                            task.remove("images");
                        }
                        if !board.show_due_dates {
                            task.remove("due");
                        }
                    }
                }
            }
        }
    }
    if let Some(graph) = graph.as_object_mut() {
        graph.remove("id");
    }
    graph
}

/// Serves the browser client at `/`. Public board links (`/?board=<id>`) are
/// rewritten with that board's Open Graph and Twitter metadata so link
/// previews in chat apps describe the shared board instead of the generic app;
/// preview crawlers never run the SPA, so the values must exist in the served
/// HTML. Unknown or unpublished ids keep the default page, which also means a
/// crawler cannot probe for private boards through this route.
#[derive(Deserialize)]
struct IndexQuery {
    board: Option<String>,
}
async fn index_page(
    Query(query): Query<IndexQuery>,
    State(state): State<AppState>,
) -> ApiResult<Html<String>> {
    let html = std::fs::read_to_string(format!("{}/index.html", web::CLIENT_ROOT)).map_err(|_| {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load client page".into())
    })?;
    let Some(public_id) = query
        .board
        .as_deref()
        .and_then(|raw| Uuid::parse_str(raw.trim()).ok())
    else {
        return Ok(Html(html));
    };
    let published: Option<(String, Uuid, i64)> = sqlx::query_as(
        "SELECT w.name,p.workspace_id,p.board_id \\\n         FROM shared_public_board p JOIN shared_workspace w ON w.id=p.workspace_id WHERE p.public_id=$1",
    )
    .bind(public_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load public board".into())
    })?;
    let Some((workspace_name, workspace_id, board_id)) = published else {
        return Ok(Html(html));
    };
    // The board's own name and description live in the workspace snapshot
    // (SQLite), mirroring how /v1/public/boards/{id} reads them.
    let snapshot: Option<Vec<u8>> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(workspace_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load public workspace".into())
        })?;
    let Some(snapshot) = snapshot else { return Ok(Html(html)); };
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-og-{public_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    if std::fs::write(&temporary, &snapshot).is_err() {
        return Ok(Html(html));
    }
    let board_meta: Option<(String, String)> = (|| {
        let sqlite = rusqlite::Connection::open(&temporary)?;
        sqlite.query_row(
            "SELECT COALESCE(name,'Untitled'),COALESCE(description,'') \\\n             FROM board WHERE id=?1 AND COALESCE(deleted,0)=0",
            [board_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
    })()
    .ok();
    let _ = std::fs::remove_file(&temporary);
    let Some((board_name, board_description)) = board_meta else {
        return Ok(Html(html));
    };
    let workspace_name = workspace_name.trim().to_string();
    let title = if workspace_name.is_empty() {
        board_name.clone()
    } else {
        format!("{board_name} · {workspace_name}")
    };
    let description = if board_description.trim().is_empty() {
        if workspace_name.is_empty() {
            "A public Taskitty board.".to_string()
        } else {
            format!("Public Taskitty board in {workspace_name}.")
        }
    } else {
        board_description.trim().to_string()
    };
    let mut page = html;
    page = replace_title(&page, &title);
    page = replace_meta_content(&page, "property", "og:title", &title);
    page = replace_meta_content(&page, "property", "og:description", &description);
    page = replace_meta_content(&page, "name", "twitter:title", &title);
    page = replace_meta_content(&page, "name", "twitter:description", &description);
    Ok(Html(page))
}

/// Escapes a value for safe embedding in an HTML attribute or element body.
fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Replaces the content of the first meta tag carrying `attr="key"` (for
/// example property="og:title"). The document is returned unchanged when the
/// tag or its content attribute is missing, so a rebuilt client page that drops
/// one of these tags still loads.
fn replace_meta_content(html: &str, attr: &str, key: &str, value: &str) -> String {
    let marker = format!("{attr}=\"{key}\"");
    let Some(marker_at) = html.find(&marker) else { return html.to_string(); };
    let after_marker = marker_at + marker.len();
    let Some(content_rel) = html[after_marker..].find("content=\"") else {
        return html.to_string();
    };
    let content_start = after_marker + content_rel + "content=\"".len();
    let Some(close_rel) = html[content_start..].find('"') else {
        return html.to_string();
    };
    let close = content_start + close_rel;
    let mut page = String::with_capacity(html.len());
    page.push_str(&html[..content_start]);
    page.push_str(&escape_html(value));
    page.push_str(&html[close..]);
    page
}

/// Replaces the text between `<title>` and `</title>`, if present.
fn replace_title(html: &str, title: &str) -> String {
    let Some(open_at) = html.find("<title>") else { return html.to_string(); };
    let open_end = open_at + "<title>".len();
    let Some(close_rel) = html[open_end..].find("</title>") else {
        return html.to_string();
    };
    let close = open_end + close_rel;
    let mut page = String::with_capacity(html.len());
    page.push_str(&html[..open_end]);
    page.push_str(&escape_html(title));
    page.push_str(&html[close..]);
    page
}

async fn public_board(
    State(state): State<AppState>,
    Path(public_id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let board: PublicBoard = sqlx::query_as("SELECT public_id,workspace_id,board_id,public_label,hidden_list_ids,show_descriptions,show_tags,show_images,show_due_dates FROM shared_public_board WHERE public_id=$1")
        .bind(public_id).fetch_optional(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load public board".into()))?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "public board not found".into()))?;
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(board.workspace_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load public workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "public workspace not found".into()))?;
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-public-{public_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open public board".into(),
        )
    })?;
    let result = (|| -> Result<Value, rusqlite::Error> {
        shared_board_payload(&rusqlite::Connection::open(&temporary)?, board.board_id)
    })();
    let _ = std::fs::remove_file(&temporary);
    let graph = result.map_err(|error| match error {
        rusqlite::Error::QueryReturnedNoRows => {
            ApiError(StatusCode::NOT_FOUND, "public board not found".into())
        }
        _ => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "public board snapshot could not be read".into(),
        ),
    })?;
    Ok(Json(redact_public_board_graph(graph, &board)))
}
async fn list_public_boards(
    State(state): State<AppState>,
) -> ApiResult<Json<Vec<PublicBoardSummary>>> {
    let boards = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT p.public_id,CASE WHEN p.public_label='' THEN w.name ELSE p.public_label END,w.name \
         FROM shared_public_board p JOIN shared_workspace w ON w.id=p.workspace_id ORDER BY p.created_at DESC",
    ).fetch_all(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not list public boards".into()))?;
    Ok(Json(
        boards
            .into_iter()
            .map(|(public_id, name, workspace_name)| PublicBoardSummary {
                public_id,
                name,
                workspace_name,
            })
            .collect(),
    ))
}
async fn register(
    State(state): State<AppState>,
    Json(input): Json<Register>,
) -> ApiResult<(StatusCode, Json<TokenResponse>)> {
    if !state.registration_enabled {
        return Err(forbidden("account creation is disabled on this server"));
    }
    validate_credentials(&input.email, &input.password)?;
    let hash = password_hash(&input.password)?;
    let id = Uuid::new_v4();
    let result =
        sqlx::query("INSERT INTO app_user (id,email,password_hash) VALUES ($1,lower($2),$3)")
            .bind(id)
            .bind(input.email.trim())
            .bind(hash)
            .execute(&state.db)
            .await;
    match result {
        Ok(_) => Ok((
            StatusCode::CREATED,
            Json(TokenResponse {
                token: token_for(id, "member".into(), &state.jwt_secret)?,
            }),
        )),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(ApiError(
            StatusCode::CONFLICT,
            "email already registered".into(),
        )),
        Err(_) => Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create user".into(),
        )),
    }
}
async fn login(
    State(state): State<AppState>,
    Json(input): Json<Login>,
) -> ApiResult<Json<TokenResponse>> {
    let email = input.email.trim().to_ascii_lowercase();
    if !login_allowed(&state, &email) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed sign-in attempts; try again in a few minutes".into(),
        ));
    }
    let row: Option<(Uuid, String, String)> =
        sqlx::query_as("SELECT id,password_hash,role FROM app_user WHERE email=lower($1)")
            .bind(&email)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load user".into(),
                )
            })?;
    let Some((id, hash, role)) = row else {
        record_login_failure(&state, email);
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid email or password".into(),
        ));
    };
    let parsed = PasswordHash::new(&hash).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "stored password hash is invalid".into(),
        )
    })?;
    if Argon2::default()
        .verify_password(input.password.as_bytes(), &parsed)
        .is_err()
    {
        record_login_failure(&state, email);
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid email or password".into(),
        ));
    }
    clear_login_failures(&state, &email);
    Ok(Json(TokenResponse {
        token: token_for(id, role, &state.jwt_secret)?,
    }))
}

/// Privileged maintenance path used only by the container command, never an
/// HTTP route. The caller must already have SSH/Docker access to the server.
async fn reset_password_from_stdin(db: &PgPool, email: &str) -> Result<(), String> {
    let mut password = String::new();
    std::io::stdin()
        .read_to_string(&mut password)
        .map_err(|error| format!("could not read replacement password: {error}"))?;
    let password = password.trim_end_matches(['\r', '\n']);
    validate_credentials(email, password).map_err(|error| error.1)?;
    let hash = password_hash(password).map_err(|error| error.1)?;
    let changed = sqlx::query("UPDATE app_user SET password_hash=$1 WHERE email=lower($2)")
        .bind(hash)
        .bind(email.trim())
        .execute(db)
        .await
        .map_err(|_| "could not reset password".to_string())?;
    if changed.rows_affected() != 1 {
        return Err("no account exists for that email address".into());
    }
    Ok(())
}
async fn create_document(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(input): Json<NewDocument>,
) -> ApiResult<(StatusCode, Json<Document>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if input.collection.trim().is_empty() || input.collection.len() > 100 {
        return Err(bad("collection must be 1 to 100 characters"));
    }
    let document = sqlx::query_as::<_, Document>("INSERT INTO document (id,owner_id,collection,data) VALUES ($1,$2,$3,$4) RETURNING id,collection,data,created_at,updated_at").bind(Uuid::new_v4()).bind(user.sub).bind(input.collection.trim()).bind(input.data).fetch_one(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not create document".into()))?;
    Ok((StatusCode::CREATED, Json(document)))
}
async fn list_documents(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> ApiResult<Json<Vec<Document>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let documents = sqlx::query_as("SELECT id,collection,data,created_at,updated_at FROM document WHERE owner_id=$1 ORDER BY updated_at DESC LIMIT 100").bind(user.sub).fetch_all(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not list documents".into()))?;
    Ok(Json(documents))
}
async fn replace_document(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<ReplaceDocument>,
) -> ApiResult<Json<Document>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let document = sqlx::query_as("UPDATE document SET data=$1,updated_at=now() WHERE id=$2 AND owner_id=$3 RETURNING id,collection,data,created_at,updated_at").bind(input.data).bind(id).bind(user.sub).fetch_optional(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not update document".into()))?.ok_or(ApiError(StatusCode::NOT_FOUND, "document not found".into()))?;
    Ok(Json(document))
}
async fn delete_document(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let result = sqlx::query("DELETE FROM document WHERE id=$1 AND owner_id=$2")
        .bind(id)
        .bind(user.sub)
        .execute(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not delete document".into(),
            )
        })?;
    if result.rows_affected() == 0 {
        Err(ApiError(StatusCode::NOT_FOUND, "document not found".into()))
    } else {
        Ok(StatusCode::NO_CONTENT)
    }
}

/// Creates an online workspace from an explicit local SQLite snapshot. The
/// creator is inserted as its immutable first owner in the same transaction.
async fn create_workspace(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(input): Json<CreateWorkspace>,
) -> ApiResult<(StatusCode, Json<WorkspaceSummary>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let name = validate_workspace_name(&input.name)?.to_string();
    let snapshot = decode_snapshot(&input.snapshot_base64)?;
    if !snapshot_managed_asset_hashes(&snapshot)?.is_empty() {
        return Err(bad(
            "workspace snapshots with managed attachments must use the staged upload endpoint",
        ));
    }
    let id = Uuid::new_v4();
    let mut tx = state.db.begin().await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not start workspace creation".into(),
        )
    })?;
    let workspace = sqlx::query_as::<_, WorkspaceSummary>(
        "INSERT INTO shared_workspace (id,owner_id,name,snapshot) VALUES ($1,$2,$3,$4) \
         RETURNING id,name,revision,'owner'::TEXT AS role,owner_id,created_at,updated_at",
    )
    .bind(id)
    .bind(user.sub)
    .bind(name)
    .bind(snapshot)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create workspace".into(),
        )
    })?;
    sqlx::query(
        "INSERT INTO shared_workspace_member (workspace_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(id)
    .bind(user.sub)
    .execute(&mut *tx)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create workspace owner membership".into(),
        )
    })?;
    tx.commit().await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not finish workspace creation".into(),
        )
    })?;
    Ok((StatusCode::CREATED, Json(workspace)))
}

/// Begins a resumable binary snapshot transfer. Creation and replacement use
/// the same private staging tables; authorization is repeated at completion.
async fn start_workspace_upload(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(input): Json<StartWorkspaceUpload>,
) -> ApiResult<(StatusCode, Json<WorkspaceUploadSession>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if input.total_bytes < 1 || input.total_bytes as usize > MAX_SNAPSHOT_BYTES {
        return Err(bad("total_bytes must be between 1 byte and 100 MiB"));
    }
    match (
        input.name.as_deref(),
        input.workspace_id,
        input.expected_revision,
    ) {
        (Some(name), None, None) => {
            validate_workspace_name(name)?;
        }
        (None, Some(id), Some(revision)) if revision > 0 => {
            if workspace_role(&state.db, id, user.sub).await? == "viewer" {
                return Err(forbidden("viewers cannot push a workspace snapshot"));
            }
        }
        _ => {
            return Err(bad(
                "provide name for a new workspace, or workspace_id and expected_revision for a replacement",
            ));
        }
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO shared_workspace_upload (id,user_id,workspace_id,workspace_name,expected_revision,total_bytes) VALUES ($1,$2,$3,$4,$5,$6)")
        .bind(id).bind(user.sub).bind(input.workspace_id).bind(input.name.map(|n| n.trim().to_string())).bind(input.expected_revision).bind(input.total_bytes).execute(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not start workspace upload".into()))?;
    Ok((
        StatusCode::CREATED,
        Json(WorkspaceUploadSession {
            id,
            chunk_bytes: WORKSPACE_UPLOAD_CHUNK_BYTES,
        }),
    ))
}

async fn upload_workspace_chunk(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, index)): Path<(Uuid, i32)>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if index < 0 || body.is_empty() || body.len() > WORKSPACE_UPLOAD_CHUNK_BYTES {
        return Err(bad("chunk must be 1 byte through 1 MiB"));
    }
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM shared_workspace_upload WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load workspace upload".into(),
                )
            })?;
    if owner != Some(user.sub) {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace upload not found".into(),
        ));
    }
    sqlx::query("INSERT INTO shared_workspace_upload_chunk (upload_id,chunk_index,payload) VALUES ($1,$2,$3) ON CONFLICT (upload_id,chunk_index) DO UPDATE SET payload=EXCLUDED.payload")
        .bind(id).bind(index).bind(body.to_vec()).execute(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not store workspace upload chunk".into()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn complete_workspace_upload(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<(StatusCode, Json<WorkspaceSummary>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let mut tx = state.db.begin().await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not complete workspace upload".into(),
        )
    })?;
    let upload: Option<(Option<Uuid>, Option<String>, Option<i64>, i64)> = sqlx::query_as("SELECT workspace_id,workspace_name,expected_revision,total_bytes FROM shared_workspace_upload WHERE id=$1 AND user_id=$2 FOR UPDATE")
        .bind(id).bind(user.sub).fetch_optional(&mut *tx).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load workspace upload".into()))?;
    let Some((workspace_id, name, expected_revision, total_bytes)) = upload else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace upload not found".into(),
        ));
    };
    let (count, max_index, bytes, snapshot): (i64, i32, i64, Option<Vec<u8>>) = sqlx::query_as("SELECT count(*),COALESCE(max(chunk_index),-1),COALESCE(sum(octet_length(payload)),0),string_agg(payload,''::bytea ORDER BY chunk_index) FROM shared_workspace_upload_chunk WHERE upload_id=$1")
        .bind(id).fetch_one(&mut *tx).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not assemble workspace upload".into()))?;
    if count < 1 || max_index as i64 + 1 != count || bytes != total_bytes {
        return Err(bad("workspace upload is incomplete"));
    }
    let snapshot = snapshot.ok_or_else(|| bad("workspace upload is incomplete"))?;
    let result = if let Some(workspace_id) = workspace_id {
        validate_snapshot_assets(&state.db, workspace_id, &snapshot).await?;
        let revision = expected_revision.expect("validated at start");
        let role = workspace_role(&state.db, workspace_id, user.sub).await?;
        sqlx::query_as::<_, WorkspaceSummary>("UPDATE shared_workspace w SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$3 RETURNING w.id,w.name,w.revision,$4::TEXT AS role,w.owner_id,w.created_at,w.updated_at")
            .bind(snapshot).bind(workspace_id).bind(revision).bind(role).fetch_optional(&mut *tx).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not update workspace snapshot".into()))?
            .ok_or_else(|| ApiError(StatusCode::CONFLICT, "workspace revision changed; pull before pushing".into()))?
    } else {
        let name = name.expect("validated at start");
        let workspace_id = Uuid::new_v4();
        let asset_hashes = snapshot_managed_asset_hashes(&snapshot)?;
        for hash in &asset_hashes {
            let staged: Option<i64> = sqlx::query_scalar(
                "SELECT byte_len FROM shared_workspace_upload_asset WHERE upload_id=$1 AND sha256=$2",
            )
            .bind(id)
            .bind(hash)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not verify staged attachments".into()))?;
            let Some(byte_len) = staged else {
                return Err(bad(
                    "workspace snapshot references an attachment that was not staged",
                ));
            };
            let bytes = std::fs::read(upload_asset_path(&state.asset_root, id, hash))
                .map_err(|_| bad("a staged attachment is missing"))?;
            if bytes.len() as i64 != byte_len || asset_hash(&bytes) != hash.as_str() {
                return Err(bad("a staged attachment failed its integrity check"));
            }
        }
        let result = sqlx::query_as::<_, WorkspaceSummary>("INSERT INTO shared_workspace (id,owner_id,name,snapshot) VALUES ($1,$2,$3,$4) RETURNING id,name,revision,'owner'::TEXT AS role,owner_id,created_at,updated_at")
            .bind(workspace_id).bind(user.sub).bind(name).bind(snapshot).fetch_one(&mut *tx).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not create workspace".into()))?;
        sqlx::query("INSERT INTO shared_workspace_member (workspace_id,user_id,role) VALUES ($1,$2,'owner')").bind(workspace_id).bind(user.sub).execute(&mut *tx).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not create workspace owner membership".into()))?;
        for hash in &asset_hashes {
            let byte_len: i64 = sqlx::query_scalar("SELECT byte_len FROM shared_workspace_upload_asset WHERE upload_id=$1 AND sha256=$2")
                .bind(id).bind(hash).fetch_one(&mut *tx).await
                .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save workspace attachment manifest".into()))?;
            sqlx::query("INSERT INTO shared_workspace_asset (workspace_id,sha256,byte_len) VALUES ($1,$2,$3)")
                .bind(workspace_id).bind(hash).bind(byte_len).execute(&mut *tx).await
                .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save workspace attachment manifest".into()))?;
        }
        if !asset_hashes.is_empty() {
            let staging = state.asset_root.join(".staging").join(id.to_string());
            let destination = state.asset_root.join(workspace_id.to_string());
            std::fs::rename(&staging, &destination).map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not promote staged workspace attachments".into(),
                )
            })?;
        }
        result
    };
    sqlx::query("DELETE FROM shared_workspace_upload WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .ok();
    tx.commit().await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not finish workspace upload".into(),
        )
    })?;
    Ok((StatusCode::CREATED, Json(result)))
}

async fn list_workspaces(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> ApiResult<Json<Vec<WorkspaceSummary>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let workspaces = sqlx::query_as::<_, WorkspaceSummary>(
        "SELECT w.id,w.name,w.revision,m.role,w.owner_id,w.created_at,w.updated_at \
         FROM shared_workspace w JOIN shared_workspace_member m ON m.workspace_id=w.id \
         WHERE m.user_id=$1 ORDER BY w.updated_at DESC",
    )
    .bind(user.sub)
    .fetch_all(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not list workspaces".into(),
        )
    })?;
    Ok(Json(workspaces))
}

async fn get_workspace_snapshot(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<WorkspaceSnapshot>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let row: Option<(String, i64, Vec<u8>)> =
        sqlx::query_as("SELECT name,revision,snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load workspace snapshot".into(),
                )
            })?;
    let Some((name, revision, snapshot)) = row else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace not found".into(),
        ));
    };
    Ok(Json(WorkspaceSnapshot {
        id,
        name,
        revision,
        snapshot_base64: BASE64.encode(snapshot),
    }))
}

/// Read-only board index for Android's shared-workspace mode. The SQLite file
/// remains authoritative; this deliberately exposes no raw snapshot bytes.
async fn shared_workspace_boards(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<SharedBoard>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let snapshot =
        snapshot.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!("taskitty-shared-{id}-{}.sqlite", Uuid::new_v4()));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Vec<SharedBoard>, rusqlite::Error> {
        let db = rusqlite::Connection::open(&temp)?;
        let mut statement = db.prepare("SELECT id,COALESCE(name,'Untitled') FROM board WHERE deleted=0 ORDER BY position,rowid")?;
        statement
            .query_map([], |row| {
                Ok(SharedBoard {
                    id: row.get(0)?,
                    name: row.get(1)?,
                })
            })?
            .collect()
    })();
    let _ = std::fs::remove_file(&temp);
    result.map(Json).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "shared workspace has an invalid Taskitty board database".into(),
        )
    })
}

fn shared_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Builds Android's read-only task payload directly from the authoritative
/// SQLite snapshot. Keep IDs and other routing fields internal, but include
/// the task metadata people need to understand work away from their desktop.
fn shared_board_payload(
    db: &rusqlite::Connection,
    board_id: i64,
) -> Result<Value, rusqlite::Error> {
    let (name, description): (String, Option<String>) = db.query_row(
        "SELECT COALESCE(name,'Untitled'),description FROM board WHERE id=?1 AND deleted=0",
        [board_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut lists = Vec::new();
    let mut st = db.prepare("SELECT id,COALESCE(name,'Untitled') FROM list WHERE board_id=?1 AND deleted=0 ORDER BY position,rowid")?;
    for list in st.query_map([board_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })? {
        let (list_id, list_name) = list?;
        let mut tasks = Vec::new();
        let mut cards = db.prepare("SELECT id,COALESCE(name,'Untitled'),COALESCE(description,''),COALESCE(done,0),COALESCE(doing,0),COALESCE(onhold,0),COALESCE(due_datetime,'') FROM card WHERE list_id=?1 AND deleted=0 ORDER BY position,rowid")?;
        for card in cards.query_map([list_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, bool>(5)?,
                r.get::<_, String>(6)?,
            ))
        })? {
            let (card_id, card_name, card_description, done, doing, on_hold, due) = card?;
            let mut tag_query = db.prepare("SELECT COALESCE(t.name,''),COALESCE(t.color,'') FROM tag t JOIN card_tag ct ON ct.tag_id=t.id WHERE ct.card_id=?1 AND COALESCE(ct.deleted,0)=0 AND COALESCE(t.deleted,0)=0 ORDER BY t.rowid")?;
            let tags: Vec<Value> = tag_query
                .query_map([card_id], |r| {
                    Ok(json!({"name": r.get::<_, String>(0)?, "color": r.get::<_, String>(1)?}))
                })?
                .collect::<Result<_, _>>()?;
            let comment_count: i64 = db.query_row(
                "SELECT COUNT(*) FROM comment WHERE card_id=?1",
                [card_id],
                |r| r.get(0),
            )?;
            let mut attachment_query = db.prepare("SELECT COALESCE(a.name,'Image'),a.file FROM attachment a JOIN card_attachment ca ON ca.attachment_id=a.id WHERE ca.card_id=?1 AND a.file IS NOT NULL ORDER BY CASE WHEN a.id=(SELECT coverAttachmentId FROM card WHERE id=?1) THEN 0 ELSE 1 END,ca.rowid")?;
            let images: Vec<Value> = attachment_query.query_map([card_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?
                .filter_map(|row| row.ok())
                .filter_map(|(name, bytes)| shared_image_mime(&bytes).filter(|_| bytes.len() <= MAX_SHARED_TASK_IMAGE_BYTES).map(|mime| json!({"name": name, "mime": mime, "data_base64": BASE64.encode(bytes)})))
                .take(4)
                .collect();
            tasks.push(json!({"id": card_id, "name": card_name, "description": card_description, "done": done, "doing": doing, "on_hold": on_hold, "due": due, "tags": tags, "comment_count": comment_count, "images": images}));
        }
        lists.push(json!({"id": list_id, "name": list_name, "tasks": tasks}));
    }
    Ok(
        json!({"id": board_id, "name": name, "description": description.unwrap_or_default(), "lists": lists}),
    )
}

async fn shared_workspace_board(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, board_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load shared workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!("taskitty-shared-{id}-{}.sqlite", Uuid::new_v4()));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Value, rusqlite::Error> {
        shared_board_payload(&rusqlite::Connection::open(&temp)?, board_id)
    })();
    let _ = std::fs::remove_file(&temp);
    result.map(Json).map_err(|error| {
        // `QueryReturnedNoRows` is the one expected reason a board read is a
        // 404. Mapping every SQLite error to 404 made schema/read failures in
        // an otherwise listed workspace look like a stale Android selection.
        if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
            ApiError(StatusCode::NOT_FOUND, "board not found in shared workspace".into())
        } else {
            tracing::error!(workspace_id = %id, board_id, error = %error, "could not read shared board snapshot");
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "shared workspace board snapshot could not be read".into())
        }
    })
}

/// Minimal task shape used for shared editing and conflict checks. Attachments,
/// tags and comments remain available through the board payload after a pull.
fn shared_task_payload(db: &rusqlite::Connection, task_id: i64) -> Result<Value, rusqlite::Error> {
    db.query_row(
        "SELECT id,list_id,COALESCE(name,'Untitled'),COALESCE(description,''),COALESCE(done,0),COALESCE(doing,0),COALESCE(onhold,0),COALESCE(due_datetime,'') FROM card WHERE id=?1 AND deleted=0",
        [task_id],
        |r| Ok(json!({"id": r.get::<_, i64>(0)?, "list_id": r.get::<_, i64>(1)?, "name": r.get::<_, String>(2)?, "description": r.get::<_, String>(3)?, "done": r.get::<_, bool>(4)?, "doing": r.get::<_, bool>(5)?, "on_hold": r.get::<_, bool>(6)?, "due": r.get::<_, String>(7)?})),
    )
}

fn shared_task_comments(
    db: &rusqlite::Connection,
    task_id: i64,
) -> Result<Vec<Value>, rusqlite::Error> {
    let mut statement = db.prepare(
        "SELECT id,COALESCE(message,''),COALESCE(added_datetime,'') FROM comment WHERE card_id=?1 ORDER BY added_datetime,rowid",
    )?;
    statement
        .query_map([task_id], |row| {
            Ok(json!({"id": row.get::<_, i64>(0)?, "message": row.get::<_, String>(1)?, "added_at": row.get::<_, String>(2)?}))
        })?
        .collect()
}

async fn shared_workspace_task_comments(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let row: Option<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT revision,snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let Some((revision, snapshot)) = row else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace not found".into(),
        ));
    };
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-comments-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Vec<Value>, rusqlite::Error> {
        let db = rusqlite::Connection::open(&temporary)?;
        db.query_row(
            "SELECT id FROM card WHERE id=?1 AND deleted=0",
            [task_id],
            |_| Ok(()),
        )?;
        shared_task_comments(&db, task_id)
    })();
    let _ = std::fs::remove_file(&temporary);
    let comments = result.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })?;
    Ok(Json(json!({"revision": revision, "comments": comments})))
}

async fn create_shared_workspace_task_comment(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
    Json(input): Json<SharedCommentCreate>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot add shared task comments"));
    }
    let message = input.message.trim();
    if input.expected_revision < 1 || message.is_empty() || message.len() > 5_000 {
        return Err(bad(
            "comment must be between 1 and 5000 characters and include expected_revision",
        ));
    }
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load shared workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-comment-create-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let created = (|| -> Result<(Vec<u8>, Value), rusqlite::Error> {
        let mut db = rusqlite::Connection::open(&temporary)?;
        let tx = db.transaction()?;
        tx.query_row(
            "SELECT id FROM card WHERE id=?1 AND deleted=0",
            [task_id],
            |_| Ok(()),
        )?;
        let added_at = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO comment (card_id,message,added_datetime) VALUES (?1,?2,?3)",
            rusqlite::params![task_id, message, added_at],
        )?;
        let comment_id = tx.last_insert_rowid();
        let comment = json!({"id": comment_id, "message": message, "added_at": added_at});
        tx.commit()?;
        Ok((
            std::fs::read(&temporary).map_err(|_| rusqlite::Error::InvalidQuery)?,
            comment,
        ))
    })();
    let _ = std::fs::remove_file(&temporary);
    let (bytes, comment) = created.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })?;
    let revision: Option<i64> = sqlx::query_scalar("UPDATE shared_workspace SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$3 RETURNING revision")
        .bind(bytes).bind(id).bind(input.expected_revision).fetch_optional(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save shared task comment".into()))?;
    let Some(revision) = revision else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; reload comments before retrying".into(),
        ));
    };
    Ok(Json(json!({"revision": revision, "comment": comment})))
}

/// Reads one shared task plus the workspace revision. Android uses this after
/// a 409 to merge non-overlapping field edits or present a real conflict.
async fn shared_workspace_task(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let row: Option<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT revision,snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let Some((revision, snapshot)) = row else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace not found".into(),
        ));
    };
    let temp = std::env::temp_dir().join(format!(
        "taskitty-shared-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Value, rusqlite::Error> {
        Ok(
            json!({"revision": revision, "task": shared_task_payload(&rusqlite::Connection::open(&temp)?, task_id)?}),
        )
    })();
    let _ = std::fs::remove_file(&temp);
    result.map(Json).map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })
}

/// Applies one shared Android task edit to the authoritative SQLite snapshot.
/// The PostgreSQL revision condition prevents a stale phone or desktop snapshot
/// from overwriting a newer change. Fields omitted from the patch are never
/// written, enabling a client-side three-way merge for disjoint field edits.
async fn edit_shared_workspace_task(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
    Json(input): Json<SharedTaskPatch>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot edit shared tasks"));
    }
    if input.expected_revision < 1 {
        return Err(bad("expected_revision must be positive"));
    }
    if input
        .name
        .as_ref()
        .is_some_and(|name| name.trim().is_empty())
    {
        return Err(bad("task name cannot be empty"));
    }
    if input.name.is_none()
        && input.description.is_none()
        && input.done.is_none()
        && input.doing.is_none()
        && input.on_hold.is_none()
        && input.due.is_none()
    {
        return Err(bad("provide at least one task field"));
    }
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let snapshot =
        snapshot.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!(
        "taskitty-shared-edit-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let update = (|| -> Result<(Vec<u8>, Value), rusqlite::Error> {
        let mut db = rusqlite::Connection::open(&temp)?;
        let tx = db.transaction()?;
        let changed = tx.execute("UPDATE card SET name=COALESCE(?1,name),description=COALESCE(?2,description),done=COALESCE(?3,done),doing=COALESCE(?4,doing),onhold=COALESCE(?5,onhold),due_datetime=COALESCE(?6,due_datetime) WHERE id=?7 AND deleted=0",
            rusqlite::params![input.name.as_deref().map(str::trim), input.description.as_deref(), input.done, input.doing, input.on_hold, input.due.as_deref(), task_id])?;
        if changed != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let task = shared_task_payload(&tx, task_id)?;
        tx.commit()?;
        Ok((
            std::fs::read(&temp).map_err(|_| rusqlite::Error::InvalidQuery)?,
            task,
        ))
    })();
    let _ = std::fs::remove_file(&temp);
    let (bytes, task) = update.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })?;
    let revision: Option<i64> = sqlx::query_scalar("UPDATE shared_workspace SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$3 RETURNING revision")
        .bind(bytes).bind(id).bind(input.expected_revision).fetch_optional(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save shared task".into()))?;
    let Some(revision) = revision else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; the task was not saved. Pull and merge before retrying."
                .into(),
        ));
    };
    Ok(Json(json!({"revision": revision, "task": task})))
}

/// Creates a shared task in one existing list. Creation is intentionally
/// title-only in the Android flow; subsequent field-level edits use PATCH and
/// receive the same revision/merge protection as every other shared edit.
async fn create_shared_workspace_task(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<SharedTaskCreate>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot create shared tasks"));
    }
    if input.expected_revision < 1 {
        return Err(bad("expected_revision must be positive"));
    }
    let name = input.name.trim();
    if name.is_empty() {
        return Err(bad("task name cannot be empty"));
    }
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let snapshot =
        snapshot.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!(
        "taskitty-shared-create-{id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let created = (|| -> Result<(Vec<u8>, Value), rusqlite::Error> {
        let mut db = rusqlite::Connection::open(&temp)?;
        let tx = db.transaction()?;
        tx.query_row(
            "SELECT id FROM list WHERE id=?1 AND deleted=0",
            [input.list_id],
            |r| r.get::<_, i64>(0),
        )?;
        let position: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position),-1)+1 FROM card WHERE list_id=?1",
            [input.list_id],
            |r| r.get(0),
        )?;
        let now = Utc::now().to_rfc3339();
        tx.execute("INSERT INTO card (list_id,position,name,added_datetime,edited_datetime,last_activity_datetime) VALUES (?1,?2,?3,?4,?4,?4)", rusqlite::params![input.list_id, position, name, now])?;
        let task_id = tx.last_insert_rowid();
        let task = shared_task_payload(&tx, task_id)?;
        tx.commit()?;
        Ok((
            std::fs::read(&temp).map_err(|_| rusqlite::Error::InvalidQuery)?,
            task,
        ))
    })();
    let _ = std::fs::remove_file(&temp);
    let (bytes, task) = created.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "list not found in shared workspace".into(),
        )
    })?;
    let revision: Option<i64> = sqlx::query_scalar("UPDATE shared_workspace SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$3 RETURNING revision")
        .bind(bytes).bind(id).bind(input.expected_revision).fetch_optional(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save shared task".into()))?;
    let Some(revision) = revision else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; the task was not created. Pull before retrying.".into(),
        ));
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({"revision": revision, "task": task})),
    ))
}

async fn replace_workspace_snapshot(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<ReplaceWorkspaceSnapshot>,
) -> ApiResult<Json<WorkspaceSummary>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let role = workspace_role(&state.db, id, user.sub).await?;
    if role == "viewer" {
        return Err(forbidden("viewers cannot push a workspace snapshot"));
    }
    if input.expected_revision < 1 {
        return Err(bad("expected_revision must be positive"));
    }
    if input.force && role != "owner" {
        return Err(forbidden("only a workspace owner can force-push"));
    }
    let snapshot = decode_snapshot(&input.snapshot_base64)?;
    validate_snapshot_assets(&state.db, id, &snapshot).await?;
    let query = if input.force {
        "UPDATE shared_workspace w SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 \
         RETURNING w.id,w.name,w.revision,$3::TEXT AS role,w.owner_id,w.created_at,w.updated_at"
    } else {
        "UPDATE shared_workspace w SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$4 \
         RETURNING w.id,w.name,w.revision,$3::TEXT AS role,w.owner_id,w.created_at,w.updated_at"
    };
    let mut request = sqlx::query_as::<_, WorkspaceSummary>(query)
        .bind(snapshot)
        .bind(id)
        .bind(role);
    if !input.force {
        request = request.bind(input.expected_revision);
    }
    match request.fetch_optional(&state.db).await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not update workspace snapshot".into(),
        )
    })? {
        Some(workspace) => Ok(Json(workspace)),
        None if input.force => Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace not found".into(),
        )),
        None => Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; pull before pushing or explicitly force-push as owner"
                .into(),
        )),
    }
}

/// Permanently removes an online workspace. Only its owner may do this; foreign
/// keys cascade memberships and abandoned upload sessions, while every local
/// SQLite source/cache remains on the user's device as a recoverable backup.
async fn delete_workspace(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    require_workspace_owner(&state.db, id, user.sub).await?;
    let result = sqlx::query("DELETE FROM shared_workspace WHERE id=$1 AND owner_id=$2")
        .bind(id)
        .bind(user.sub)
        .execute(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not delete shared workspace".into(),
            )
        })?;
    if result.rows_affected() == 0 {
        Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace not found".into(),
        ))
    } else {
        Ok(StatusCode::NO_CONTENT)
    }
}

async fn list_workspace_members(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<WorkspaceMember>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let members = sqlx::query_as::<_, WorkspaceMember>(
        "SELECT m.user_id,u.email,m.role FROM shared_workspace_member m JOIN app_user u ON u.id=m.user_id WHERE m.workspace_id=$1 ORDER BY m.role DESC,u.email",
    ).bind(id).fetch_all(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not list workspace members".into()))?;
    Ok(Json(members))
}

async fn add_workspace_member(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<AddWorkspaceMember>,
) -> ApiResult<(StatusCode, Json<WorkspaceMember>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    require_workspace_owner(&state.db, id, user.sub).await?;
    let role = validate_member_role(&input.role)?;
    let email = input.email.trim().to_ascii_lowercase();
    let member = sqlx::query_as::<_, WorkspaceMember>(
        "INSERT INTO shared_workspace_member (workspace_id,user_id,role) \
         SELECT $1,id,$2 FROM app_user WHERE email=$3 \
         ON CONFLICT (workspace_id,user_id) DO UPDATE SET role=EXCLUDED.role \
         RETURNING user_id,(SELECT email FROM app_user WHERE id=user_id) AS email,role",
    )
    .bind(id)
    .bind(role)
    .bind(email)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not add workspace member".into(),
        )
    })?
    .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "user is not registered".into()))?;
    Ok((StatusCode::CREATED, Json(member)))
}

async fn change_workspace_member_role(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
    Json(input): Json<ChangeWorkspaceMemberRole>,
) -> ApiResult<Json<WorkspaceMember>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    require_workspace_owner(&state.db, id, user.sub).await?;
    let role = validate_member_role(&input.role)?;
    let member = sqlx::query_as::<_, WorkspaceMember>(
        "UPDATE shared_workspace_member SET role=$1 WHERE workspace_id=$2 AND user_id=$3 AND role <> 'owner' \
         RETURNING user_id,(SELECT email FROM app_user WHERE id=user_id) AS email,role",
    ).bind(role).bind(id).bind(user_id).fetch_optional(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not update workspace member".into()))?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "member not found or is the workspace owner".into()))?;
    Ok(Json(member))
}

async fn remove_workspace_member(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    require_workspace_owner(&state.db, id, user.sub).await?;
    let result = sqlx::query("DELETE FROM shared_workspace_member WHERE workspace_id=$1 AND user_id=$2 AND role <> 'owner'")
        .bind(id).bind(user_id).execute(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not remove workspace member".into()))?;
    if result.rows_affected() == 0 {
        Err(ApiError(
            StatusCode::NOT_FOUND,
            "member not found or is the workspace owner".into(),
        ))
    } else {
        Ok(StatusCode::NO_CONTENT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_validation_rejects_invalid_or_oversized_input() {
        assert_eq!(
            decode_snapshot(&BASE64.encode(b"sqlite")).unwrap(),
            b"sqlite"
        );
        assert!(decode_snapshot("not base64!").is_err());
        assert!(decode_snapshot(&BASE64.encode(Vec::<u8>::new())).is_err());
        assert!(decode_snapshot(&BASE64.encode(vec![0; 100 * 1024 * 1024 + 1])).is_err());
    }

    #[test]
    fn membership_roles_do_not_allow_ownership_transfer() {
        assert_eq!(validate_member_role(" editor ").unwrap(), "editor");
        assert_eq!(validate_member_role("VIEWER").unwrap(), "viewer");
        assert!(validate_member_role("owner").is_err());
        assert!(validate_member_role("admin").is_err());
    }

    #[test]
    fn managed_asset_hashes_are_canonical_and_integrity_checked() {
        let hash = asset_hash(b"taskitty attachment");
        assert_eq!(hash.len(), 64);
        assert_eq!(normalized_asset_hash(&hash).unwrap(), hash);
        assert!(normalized_asset_hash(&hash.to_ascii_uppercase()).is_err());
        assert!(normalized_asset_hash("../not-a-hash").is_err());
        assert!(normalized_asset_hash("f00d").is_err());
    }

    #[test]
    fn shared_task_images_are_limited_to_previewable_formats() {
        assert_eq!(
            shared_image_mime(&[0x89, 0x50, 0x4E, 0x47]),
            Some("image/png")
        );
        assert_eq!(shared_image_mime(&[0xFF, 0xD8, 0xFF]), Some("image/jpeg"));
        assert_eq!(shared_image_mime(b"GIF89a"), Some("image/gif"));
        assert_eq!(shared_image_mime(b"not an image"), None);
    }

    #[test]
    fn shared_task_payload_keeps_editable_fields_and_routing() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE card (id INTEGER PRIMARY KEY,list_id INTEGER,name TEXT,description TEXT,done INTEGER,doing INTEGER,onhold INTEGER,due_datetime TEXT,deleted INTEGER)").unwrap();
        db.execute(
            "INSERT INTO card VALUES (7,3,'Ship','Keep details',1,0,1,'2026-10-01T00:00:00Z',0)",
            [],
        )
        .unwrap();
        let task = shared_task_payload(&db, 7).unwrap();
        assert_eq!(task["id"], 7);
        assert_eq!(task["list_id"], 3);
        assert_eq!(task["name"], "Ship");
        assert_eq!(task["description"], "Keep details");
        assert_eq!(task["done"], true);
        assert_eq!(task["on_hold"], true);
        assert_eq!(task["due"], "2026-10-01T00:00:00Z");
    }

    #[test]
    fn public_board_meta_rewrites_title_and_social_tags() {
        let html = "<title>Taskitty — Projects, organized</title>\n<meta property=\"og:title\" content=\"Taskitty — Projects, organized\">\n<meta property=\"og:description\" content=\"A friendly workspace.\">\n<meta name=\"twitter:title\" content=\"Taskitty — Projects, organized\">\n<meta name=\"twitter:description\" content=\"A friendly workspace.\">";
        let page = replace_title(html, "Release Plan · Demo Workspace");
        let page = replace_meta_content(&page, "property", "og:title", "Release Plan · Demo Workspace");
        let page = replace_meta_content(&page, "property", "og:description", "Ship the \"big\" release & more");
        let page = replace_meta_content(&page, "name", "twitter:title", "Release Plan · Demo Workspace");
        let page = replace_meta_content(&page, "name", "twitter:description", "Ship the \"big\" release & more");
        assert!(page.contains("<title>Release Plan · Demo Workspace</title>"));
        assert!(page.contains("property=\"og:title\" content=\"Release Plan · Demo Workspace\""));
        assert!(page.contains("property=\"og:description\" content=\"Ship the &quot;big&quot; release &amp; more\""));
        assert!(page.contains("name=\"twitter:title\" content=\"Release Plan · Demo Workspace\""));
        assert!(page.contains("name=\"twitter:description\" content=\"Ship the &quot;big&quot; release &amp; more\""));
    }

    #[test]
    fn public_board_meta_leaves_missing_tags_untouched() {
        let html = "<title>Taskitty</title><meta property=\"og:type\" content=\"website\">";
        assert_eq!(
            replace_title(html, "Board"),
            "<title>Board</title><meta property=\"og:type\" content=\"website\">"
        );
        assert_eq!(replace_meta_content(html, "property", "og:title", "Board"), html);
    }

    #[test]
    fn public_board_meta_escapes_attribute_breakouts() {
        let html = "<meta property=\"og:title\" content=\"default\">";
        let page = replace_meta_content(
            html,
            "property",
            "og:title",
            "x\"><script>alert(1)</script>",
        );
        assert!(page.contains("content=\"x&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\""));
        assert!(!page.contains("<script>"));
    }

    #[test]
    fn shared_task_comments_match_taskitty_schema_and_return_in_order() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE comment (id INTEGER PRIMARY KEY,trelloCommentId TEXT,card_id INTEGER,author_id INTEGER,message TEXT,added_datetime TEXT,addedInVersion TEXT,edited_datetime TEXT,editedInVersion TEXT); INSERT INTO comment (id,card_id,message,added_datetime) VALUES (1,7,'First','2026-09-01T00:00:00Z'),(3,7,'Second','2026-09-03T00:00:00Z');").unwrap();
        let comments = shared_task_comments(&db, 7).unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0]["message"], "First");
        assert_eq!(comments[1]["message"], "Second");
    }

    #[test]
    fn public_graph_removes_hidden_lists_and_disabled_fields() {
        let board = PublicBoard {
            public_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            board_id: 1,
            public_label: String::new(),
            hidden_list_ids: json!([2]),
            show_descriptions: false,
            show_tags: false,
            show_images: false,
            show_due_dates: false,
        };
        let graph = json!({
            "id": 1,
            "lists": [
                {"id": 2, "name": "Private", "tasks": []},
                {"id": 3, "name": "Public", "tasks": [{
                    "id": 4, "name": "Ship", "description": "secret", "tags": ["internal"],
                    "images": ["image"], "due": "tomorrow", "comment_count": 3
                }]}
            ]
        });
        let graph = redact_public_board_graph(graph, &board);
        assert!(graph.get("id").is_none());
        assert_eq!(graph["lists"].as_array().unwrap().len(), 1);
        let task = &graph["lists"][0]["tasks"][0];
        assert!(task.get("id").is_none());
        assert!(task.get("description").is_none());
        assert!(task.get("tags").is_none());
        assert!(task.get("images").is_none());
        assert!(task.get("due").is_none());
        assert!(task.get("comment_count").is_none());
    }

    #[test]
    fn snapshot_asset_keys_reject_malformed_managed_reference() {
        let path =
            std::env::temp_dir().join(format!("taskitty-asset-key-{}.sqlite", Uuid::new_v4()));
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE attachment (file BLOB,filePath TEXT); INSERT INTO attachment VALUES (NULL,'taskitty-assets/not-a-hash');").unwrap();
        drop(db);
        let snapshot = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(snapshot_managed_asset_hashes(&snapshot).is_err());
    }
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
        if command != "reset-password" {
            panic!("unknown command; use reset-password EMAIL");
        }
        let email = args
            .next()
            .expect("usage: global-data-service reset-password EMAIL");
        if args.next().is_some() {
            panic!("usage: global-data-service reset-password EMAIL");
        }
        reset_password_from_stdin(&db, &email)
            .await
            .unwrap_or_else(|error| panic!("password reset failed: {error}"));
        println!("Password reset completed.");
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
    let registration_enabled = matches!(
        env::var("ALLOW_REGISTRATION")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    );
    let state = AppState {
        db,
        jwt_secret: Arc::new(jwt_secret),
        login_failures: Arc::new(Mutex::new(HashMap::new())),
        asset_root: Arc::new(asset_root),
        registration_enabled,
    };
    let app = Router::new()
        .route("/", get(index_page))
        .route("/backstage", get_service(ServeFile::new(format!("{}/index.html", web::CLIENT_ROOT))))
        .nest_service("/assets", ServeDir::new(format!("{}/assets", web::CLIENT_ROOT)))
        // Vite copies files from `web/public` to the dist root. Serve those
        // root paths too (`/favicon.png`, `/taskitty.png`, and the shared CSS);
        // without this fallback, their HTML metadata points at 404s in prod.
        .fallback_service(ServeDir::new(web::CLIENT_ROOT))
        .route("/health", get(health))
        .route("/v1/settings", get(public_settings))
        .route("/v1/public/boards", get(list_public_boards))
        .route("/v1/public/boards/{public_id}", get(public_board))
        .route("/v1/auth/register", post(register))
        .route("/v1/auth/login", post(login))
        .route("/v1/documents", post(create_document).get(list_documents))
        .route(
            "/v1/documents/{id}",
            axum::routing::put(replace_document).delete(delete_document),
        )
        .route(
            "/v1/workspaces",
            post(create_workspace)
                .get(list_workspaces)
                .layer(DefaultBodyLimit::max(MAX_WORKSPACE_JSON_BYTES)),
        )
        .route(
            "/v1/workspaces/{id}/snapshot",
            get(get_workspace_snapshot)
                .put(replace_workspace_snapshot)
                .layer(DefaultBodyLimit::max(MAX_WORKSPACE_JSON_BYTES)),
        )
        .route(
            "/v1/workspaces/{id}",
            axum::routing::delete(delete_workspace),
        )
        .route(
            "/v1/shared-workspaces/{id}/boards",
            get(shared_workspace_boards),
        )
        .route(
            "/v1/shared-workspaces/{id}/boards/{board_id}",
            get(shared_workspace_board),
        )
        .route(
            "/v1/shared-workspaces/{id}/boards/{board_id}/layout",
            get(board_api::shared_board_layout),
        )
        .route(
            "/v1/shared-workspaces/{id}/lists/{list_id}/tasks",
            get(board_api::shared_list_task_page),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks",
            post(create_shared_workspace_task),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks/{task_id}",
            get(shared_workspace_task).patch(edit_shared_workspace_task),
        )
        .route(
            "/v1/shared-workspaces/{id}/tasks/{task_id}/comments",
            get(shared_workspace_task_comments).post(create_shared_workspace_task_comment),
        )
        .route(
            "/v1/shared-workspaces/{id}/assets",
            get(list_shared_workspace_assets),
        )
        .route(
            "/v1/shared-workspaces/{id}/assets/{hash}",
            get(get_shared_workspace_asset)
                .put(put_shared_workspace_asset)
                .layer(DefaultBodyLimit::max(MAX_SHARED_ASSET_BYTES)),
        )
        .route("/v1/workspace-uploads", post(start_workspace_upload))
        .route(
            "/v1/workspace-uploads/{id}/chunks/{index}",
            axum::routing::put(upload_workspace_chunk)
                .layer(DefaultBodyLimit::max(WORKSPACE_UPLOAD_CHUNK_BYTES)),
        )
        .route(
            "/v1/workspace-uploads/{id}/assets/{hash}",
            axum::routing::put(put_workspace_upload_asset)
                .layer(DefaultBodyLimit::max(MAX_SHARED_ASSET_BYTES)),
        )
        .route(
            "/v1/workspace-uploads/{id}/complete",
            post(complete_workspace_upload),
        )
        .route(
            "/v1/workspaces/{id}/members",
            get(list_workspace_members).post(add_workspace_member),
        )
        .route(
            "/v1/workspaces/{id}/public-boards",
            get(list_public_board_settings).put(save_public_board_settings),
        )
        .route(
            "/v1/workspaces/{id}/members/{user_id}",
            axum::routing::put(change_workspace_member_role).delete(remove_workspace_member),
        )
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state);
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
