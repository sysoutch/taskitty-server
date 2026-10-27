//! Browser-facing attachment API for shared workspaces.
//!
//! Browsers never route attachment bytes through this service: an editor asks
//! for a short-lived presigned PUT, uploads straight to MinIO, then confirms
//! the object so the server re-downloads and re-hashes it before the manifest
//! may reference it. Downloads are likewise handed out as presigned GET URLs
//! after a membership check. Task-level attach/detach rewrites the embedded
//! SQLite snapshot with the same revision protection every shared edit uses.

use std::collections::HashMap;
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::MAX_SHARED_ASSET_BYTES;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad, forbidden};
use crate::storage::ObjectStore;
use crate::workspaces::assets::{SharedAsset, asset_hash, normalized_asset_hash};
use crate::workspaces::workspace_role;

/// Presigned upload URLs stay valid long enough for a slow 50 MiB upload but
/// short enough that a leaked URL is not a standing invitation.
const PRESIGN_TTL: Duration = Duration::from_secs(30 * 60);
/// Download URLs are single-use conveniences; minting another is one request.
const DOWNLOAD_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Deserialize)]
pub(crate) struct PresignAsset {
    hash: String,
    byte_len: i64,
    content_type: String,
}

#[derive(Serialize)]
pub(crate) struct PresignedUpload {
    upload_url: String,
    hash: String,
    byte_len: i64,
}

/// Exchanges a validated (hash, size, type) triple for a presigned PUT the
/// browser can use to stream bytes straight into MinIO. The content length and
/// type are locked into the signature, so the upload cannot smuggle in more or
/// differently-labelled bytes than declared here.
pub(crate) async fn presign_workspace_asset(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<PresignAsset>,
) -> ApiResult<(StatusCode, Json<PresignedUpload>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot upload workspace attachments"));
    }
    let hash = normalized_asset_hash(&input.hash)?.to_string();
    if input.byte_len < 1 || input.byte_len as usize > MAX_SHARED_ASSET_BYTES {
        return Err(bad("attachment must be between 1 byte and 50 MiB"));
    }
    let content_type = input.content_type.trim();
    if content_type.is_empty() || content_type.len() > 255 || content_type.contains('\0') {
        return Err(bad(
            "content_type must be a non-empty MIME type of at most 255 characters",
        ));
    }
    let key = ObjectStore::workspace_key(id, &hash);
    let upload_url = state
        .object_store
        .presigned_put_url(&key, content_type, input.byte_len, PRESIGN_TTL)
        .await
        .map_err(|error| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not sign the upload URL: {error}"),
            )
        })?;
    Ok((
        StatusCode::CREATED,
        Json(PresignedUpload {
            upload_url,
            hash,
            byte_len: input.byte_len,
        }),
    ))
}

#[derive(Deserialize)]
pub(crate) struct ConfirmAsset {
    hash: String,
    /// Original filename for future downloads; optional and sanitized.
    #[serde(default)]
    name: Option<String>,
}

/// Re-downloads a just-uploaded object and re-hashes it before the manifest may
/// reference it. A browser holding a presigned URL cannot mint manifest rows on
/// its own; this is the only gate between "bytes in the bucket" and "asset of
/// this workspace". Objects that exist only on the legacy volume (desktop
/// uploads from before the migration) are promoted into the bucket here.
pub(crate) async fn confirm_workspace_asset(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<ConfirmAsset>,
) -> ApiResult<(StatusCode, Json<SharedAsset>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot upload workspace attachments"));
    }
    let hash = normalized_asset_hash(&input.hash)?.to_string();
    let name = input
        .name
        .as_deref()
        .map(sanitize_attachment_name)
        .filter(|name| !name.is_empty());
    let key = ObjectStore::workspace_key(id, &hash);
    let bytes = ensure_bucket_object(&state, &key, &hash).await?;
    if (bytes.len() as i64) > MAX_SHARED_ASSET_BYTES as i64 {
        return Err(bad("attachment must be between 1 byte and 50 MiB"));
    }
    let asset = sqlx::query_as::<_, SharedAsset>(
        "INSERT INTO shared_workspace_asset (workspace_id,sha256,byte_len,name) \
         VALUES ($1,$2,$3,$4) \
         ON CONFLICT (workspace_id,sha256) DO UPDATE SET \
             name=COALESCE(excluded.name,shared_workspace_asset.name) \
         RETURNING sha256,byte_len,name",
    )
    .bind(id)
    .bind(&hash)
    .bind(bytes.len() as i64)
    .bind(name)
    .fetch_one(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not save workspace attachment manifest".into(),
        )
    })?;
    Ok((StatusCode::CREATED, Json(asset)))
}

#[derive(Serialize)]
pub(crate) struct DownloadUrl {
    url: String,
    name: Option<String>,
}

/// Mints a short-lived presigned GET for one manifest-listed attachment after
/// confirming the caller is a member. The filename rides along in the signed
/// Content-Disposition so the browser saves it under its original name.
pub(crate) async fn workspace_asset_download_url(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, hash)): Path<(Uuid, String)>,
) -> ApiResult<Json<DownloadUrl>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let hash = normalized_asset_hash(&hash)?;
    let name: Option<String> = sqlx::query_scalar(
        "SELECT name FROM shared_workspace_asset WHERE workspace_id=$1 AND sha256=$2",
    )
    .bind(id)
    .bind(hash)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not load workspace asset manifest".into(),
        )
    })?;
    let Some(name) = name else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace attachment not found".into(),
        ));
    };
    let key = ObjectStore::workspace_key(id, hash);
    ensure_bucket_object(&state, &key, hash).await?;
    let fallback_name = sanitize_attachment_name(hash);
    let display_name = if name.trim().is_empty() {
        fallback_name.as_str()
    } else {
        name.as_str()
    };
    let disposition = format!("attachment; filename=\"{display_name}\"");
    let url = state
        .object_store
        .presigned_get_url(&key, Some(&disposition), DOWNLOAD_TTL)
        .await
        .map_err(|error| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not sign the download URL: {error}"),
            )
        })?;
    Ok(Json(DownloadUrl {
        url,
        name: Some(name),
    }))
}

/// Strips directory components and quote characters so a stored filename can be
/// embedded in a signed Content-Disposition header safely.
fn sanitize_attachment_name(name: &str) -> String {
    let tail = name.rsplit(['/', '\\']).next().unwrap_or("");
    tail.replace('"', "").replace('\\', "")
}

#[derive(Serialize)]
pub(crate) struct TaskAttachment {
    attachment_id: i64,
    name: String,
    hash: String,
    /// `None` when the manifest row is missing (a dangling reference left by a
    /// partial migration); the client should treat it as un-downloadable.
    byte_len: Option<i64>,
}

/// Lists the managed attachments linked to one task. Embedded legacy BLOBs are
/// not listed here; they travel inside snapshots and render from memory.
pub(crate) async fn list_task_attachments(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Vec<TaskAttachment>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let snapshot = load_snapshot(&state, id).await?;
    let rows =
        with_snapshot_sqlite(&snapshot, |db| list_managed_refs(db, task_id)).map_err(|error| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not list task attachments: {error}"),
            )
        })?;
    Ok(Json(enrich_task_attachments(&state, id, rows).await?))
}

#[derive(Deserialize)]
pub(crate) struct AttachAsset {
    hash: String,
    expected_revision: i64,
}

/// Links a confirmed workspace asset to one task by rewriting the snapshot. The
/// attachment row is deduplicated on its managed path so two tasks sharing an
/// object share one row, exactly like desktop's content addressing.
pub(crate) async fn attach_task_asset(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
    Json(input): Json<AttachAsset>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot attach attachments to tasks"));
    }
    if input.expected_revision < 1 {
        return Err(bad("expected_revision must be positive"));
    }
    let hash = normalized_asset_hash(&input.hash)?.to_string();
    // Only confirmed assets may be linked: the manifest row is the gate between
    // "bytes in the bucket" and "part of this workspace".
    let name: Option<String> = sqlx::query_scalar(
        "SELECT name FROM shared_workspace_asset WHERE workspace_id=$1 AND sha256=$2",
    )
    .bind(id)
    .bind(&hash)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not load workspace asset manifest".into(),
        )
    })?;
    if name.is_none() {
        return Err(bad(
            "attachment is not part of this workspace; upload and confirm it first",
        ));
    }
    let (revision, rows) = snapshot_task_rewrite(&state, id, input.expected_revision, move |tx| {
        tx.query_row(
            "SELECT 1 FROM card WHERE id=?1 AND deleted=0",
            [task_id],
            |_| Ok(()),
        )
        .map_err(|_| RewriteError::NotFound("task not found in shared workspace".into()))?;
        let path = format!("taskitty-assets/{hash}");
        let attachment_id: i64 = match tx.query_row(
            "SELECT id FROM attachment WHERE file IS NULL AND filePath=?1",
            [path.clone()],
            |row| row.get(0),
        ) {
            Ok(existing) => existing,
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                let display_name = name.clone().unwrap_or_else(|| hash.clone());
                tx.execute(
                    "INSERT INTO attachment (name,filePath,file) VALUES (?1,?2,NULL)",
                    rusqlite::params![display_name, path],
                )?;
                tx.last_insert_rowid()
            }
            Err(error) => return Err(RewriteError::Sql(error)),
        };
        let linked: i64 = tx.query_row(
            "SELECT COUNT(*) FROM card_attachment WHERE card_id=?1 AND attachment_id=?2",
            [task_id, attachment_id],
            |row| row.get(0),
        )?;
        if linked == 0 {
            tx.execute(
                "INSERT INTO card_attachment (card_id,attachment_id) VALUES (?1,?2)",
                rusqlite::params![task_id, attachment_id],
            )?;
        }
        let rows = list_managed_refs(tx, task_id)?;
        Ok(rows)
    })
    .await?;
    let attachments = enrich_task_attachments(&state, id, rows).await?;
    Ok(Json(
        json!({ "revision": revision, "attachments": attachments }),
    ))
}

#[derive(Deserialize)]
pub(crate) struct ExpectedRevision {
    expected_revision: i64,
}

/// Unlinks one attachment from a task. The shared attachment row is removed
/// only when no other card still references it (dedup-aware); the object and its
/// manifest row survive because another task may use the same digest.
pub(crate) async fn detach_task_asset(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id, attachment_id)): Path<(Uuid, i64, i64)>,
    Query(query): Query<ExpectedRevision>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot detach attachments from tasks"));
    }
    if query.expected_revision < 1 {
        return Err(bad("expected_revision must be positive"));
    }
    let (revision, ()) = snapshot_task_rewrite(&state, id, query.expected_revision, move |tx| {
        // Only managed (content-addressed) attachments may be detached here;
        // embedded legacy BLOBs belong to the desktop snapshot flow.
        let is_managed: bool = tx
            .query_row(
                "SELECT COALESCE(file IS NULL AND filePath LIKE 'taskitty-assets/%', false) \
                 FROM attachment WHERE id=?1",
                [attachment_id],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !is_managed {
            return Err(RewriteError::Conflict(
                "only managed attachments can be detached through this endpoint".into(),
            ));
        }
        let removed = tx.execute(
            "DELETE FROM card_attachment WHERE card_id=?1 AND attachment_id=?2",
            rusqlite::params![task_id, attachment_id],
        )?;
        if removed == 0 {
            return Err(RewriteError::NotFound(
                "attachment is not linked to this task".into(),
            ));
        }
        let remaining: i64 = tx.query_row(
            "SELECT COUNT(*) FROM card_attachment WHERE attachment_id=?1",
            [attachment_id],
            |row| row.get(0),
        )?;
        if remaining == 0 {
            tx.execute(
                "DELETE FROM attachment WHERE id=?1 AND file IS NULL \
                 AND filePath LIKE 'taskitty-assets/%'",
                [attachment_id],
            )?;
        }
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "revision": revision })))
}

/// Streams one attachment linked to a task to a member who explicitly asked
/// for it (Android shows placeholders and downloads only on confirmation).
/// Serves both embedded legacy BLOBs from the snapshot and managed objects,
/// which are re-hashed against their content address before leaving.
pub(crate) async fn download_task_attachment(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id, attachment_id)): Path<(Uuid, i64, i64)>,
) -> ApiResult<axum::response::Response> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let snapshot = load_snapshot(&state, id).await?;
    let row = with_snapshot_sqlite(&snapshot, |db| {
        db.query_row(
            "SELECT COALESCE(a.name,''),a.file,a.filePath FROM attachment a \
             JOIN card_attachment ca ON ca.attachment_id=a.id \
             WHERE ca.card_id=?1 AND a.id=?2 LIMIT 1",
            rusqlite::params![task_id, attachment_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
    });
    let not_found = || ApiError(StatusCode::NOT_FOUND, "attachment not found".into());
    let (name, embedded, path) = match row {
        Ok(row) => row,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Err(not_found()),
        Err(_) => {
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read task attachments".into(),
            ));
        }
    };
    let bytes = match embedded {
        Some(bytes) => bytes,
        None => {
            let hash = path
                .as_deref()
                .and_then(|path| path.strip_prefix("taskitty-assets/"))
                .ok_or_else(not_found)?;
            let hash = normalized_asset_hash(hash)?;
            let bytes = state
                .object_store
                .get_object(&ObjectStore::workspace_key(id, hash))
                .await
                .map_err(|_| not_found())?;
            if asset_hash(&bytes) != hash {
                return Err(ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "stored workspace attachment failed its integrity check".into(),
                ));
            }
            bytes
        }
    };
    if bytes.is_empty() || bytes.len() > MAX_SHARED_ASSET_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "attachment is empty or too large to download".into(),
        ));
    }
    let safe_name = sanitize_attachment_name(&name);
    let safe_name: String = safe_name
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    let file_name = if safe_name.trim().is_empty() {
        "attachment".to_string()
    } else {
        safe_name
    };
    // Header values must be visible ASCII; non-ASCII names fall back to the
    // RFC 5987 encoded form so the client still sees the original name.
    let ascii: String = file_name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded: String = file_name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let disposition = format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}");
    let disposition = axum::http::HeaderValue::from_str(&disposition)
        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("attachment"));
    use axum::response::IntoResponse;
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("application/octet-stream"),
            ),
            (axum::http::header::CONTENT_DISPOSITION, disposition),
            (
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("private, no-store"),
            ),
            (
                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                axum::http::HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// Failure classes a snapshot rewrite can report back to the caller.
enum RewriteError {
    /// The referenced task or attachment link does not exist (HTTP 404).
    NotFound(String),
    /// The operation is not allowed on this kind of attachment (HTTP 409).
    Conflict(String),
    /// Anything else is a server-side fault (HTTP 500).
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for RewriteError {
    fn from(error: rusqlite::Error) -> Self {
        RewriteError::Sql(error)
    }
}

/// Loads the authoritative snapshot bytes or 404s when the workspace is gone.
async fn load_snapshot(state: &AppState, workspace_id: Uuid) -> ApiResult<Vec<u8>> {
    sqlx::query_scalar::<_, Vec<u8>>("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(workspace_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load shared workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))
}

/// Runs one synchronous SQLite read against a temporary copy of the snapshot.
fn with_snapshot_sqlite<T>(
    snapshot: &[u8],
    action: impl FnOnce(&rusqlite::Connection) -> Result<T, rusqlite::Error>,
) -> Result<T, rusqlite::Error> {
    let temp = std::env::temp_dir().join(format!("taskitty-attach-read-{}.sqlite", Uuid::new_v4()));
    if std::fs::write(&temp, snapshot).is_err() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let result = (|| -> Result<T, rusqlite::Error> {
        let db = rusqlite::Connection::open(&temp)?;
        action(&db)
    })();
    let _ = std::fs::remove_file(&temp);
    result
}

/// Reads the managed attachment rows linked to one task: (id, name, hash).
fn list_managed_refs(
    db: &rusqlite::Connection,
    task_id: i64,
) -> Result<Vec<(i64, String, String)>, rusqlite::Error> {
    let mut statement = db.prepare(
        "SELECT a.id,COALESCE(a.name,''),a.filePath FROM attachment a \
         JOIN card_attachment ca ON ca.attachment_id=a.id \
         WHERE ca.card_id=?1 AND a.file IS NULL AND a.filePath LIKE 'taskitty-assets/%' \
         ORDER BY ca.rowid",
    )?;
    statement
        .query_map([task_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect()
}

/// Fills in manifest sizes so the client can show file sizes and detect
/// dangling references (attachment rows whose digest left the manifest).
async fn enrich_task_attachments(
    state: &AppState,
    workspace_id: Uuid,
    rows: Vec<(i64, String, String)>,
) -> ApiResult<Vec<TaskAttachment>> {
    let mut attachments = Vec::with_capacity(rows.len());
    if !rows.is_empty() {
        let hashes: Vec<String> = rows
            .iter()
            .map(|(_, _, path)| {
                path.strip_prefix("taskitty-assets/")
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        let manifest: Vec<(String, i64)> = sqlx::query_as(
            "SELECT sha256,byte_len FROM shared_workspace_asset \
             WHERE workspace_id=$1 AND sha256 = ANY($2)",
        )
        .bind(workspace_id)
        .bind(hashes)
        .fetch_all(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load workspace asset manifest".into(),
            )
        })?;
        let sizes: HashMap<&str, i64> = manifest
            .iter()
            .map(|(hash, byte_len)| (hash.as_str(), *byte_len))
            .collect();
        for (attachment_id, name, path) in rows {
            let hash = path.strip_prefix("taskitty-assets/").unwrap_or_default();
            attachments.push(TaskAttachment {
                attachment_id,
                name: if name.is_empty() {
                    hash.to_string()
                } else {
                    name
                },
                hash: hash.to_string(),
                byte_len: sizes.get(hash).copied(),
            });
        }
    }
    Ok(attachments)
}

/// Returns the object's bytes and guarantees the canonical copy exists in the
/// bucket itself (promoting a legacy-volume-only object when needed), so a
/// presigned GET never depends on the migration window.
async fn ensure_bucket_object(state: &AppState, key: &str, hash: &str) -> ApiResult<Vec<u8>> {
    let bytes = state.object_store.get_object(key).await.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "workspace attachment is missing from storage".into(),
        )
    })?;
    if asset_hash(&bytes) != hash {
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "stored workspace attachment failed its integrity check".into(),
        ));
    }
    match state.object_store.head_object(key).await.map_err(|error| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not check object storage: {error}"),
        )
    })? {
        Some(_) => {}
        None => {
            state
                .object_store
                .put_object(key, bytes.clone(), "application/octet-stream")
                .await
                .map_err(|error| {
                    ApiError(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("could not store workspace attachment: {error}"),
                    )
                })?;
        }
    }
    Ok(bytes)
}

/// Loads the authoritative snapshot, applies one synchronous SQLite mutation
/// inside a transaction, and commits it back with the same revision guard every
/// shared edit uses. Returns the new revision plus whatever the mutation built.
async fn snapshot_task_rewrite<T>(
    state: &AppState,
    workspace_id: Uuid,
    expected_revision: i64,
    action: impl FnOnce(&mut rusqlite::Transaction) -> Result<T, RewriteError> + Send,
) -> ApiResult<(i64, T)>
where
    T: Send,
{
    let snapshot = load_snapshot(state, workspace_id).await?;
    let temp = std::env::temp_dir().join(format!(
        "taskitty-attach-write-{workspace_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    if let Err(error) = std::fs::write(&temp, &snapshot) {
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not open shared workspace: {error}"),
        ));
    }
    let result = (|| -> Result<(Vec<u8>, T), RewriteError> {
        let mut db = rusqlite::Connection::open(&temp)?;
        let mut tx = db.transaction()?;
        let payload = action(&mut tx)?;
        tx.commit()?;
        let bytes = std::fs::read(&temp).map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok((bytes, payload))
    })();
    let _ = std::fs::remove_file(&temp);
    let (bytes, payload) = result.map_err(|error| match error {
        RewriteError::NotFound(message) => ApiError(StatusCode::NOT_FOUND, message),
        RewriteError::Conflict(message) => ApiError(StatusCode::CONFLICT, message),
        RewriteError::Sql(error) => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not update task attachments: {error}"),
        ),
    })?;
    let revision: Option<i64> = sqlx::query_scalar(
        "UPDATE shared_workspace SET snapshot=$1,revision=revision+1,updated_at=now() \
         WHERE id=$2 AND revision=$3 RETURNING revision",
    )
    .bind(bytes)
    .bind(workspace_id)
    .bind(expected_revision)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not save task attachments".into(),
        )
    })?;
    let Some(revision) = revision else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; pull and retry the change".into(),
        ));
    };
    Ok((revision, payload))
}
