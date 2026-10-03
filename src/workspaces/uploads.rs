//! Resumable binary workspace uploads: session start, chunked transfer, staged
//! attachment objects, and completion that promotes the snapshot into a new or
//! existing workspace.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::AppState;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad, forbidden};
use crate::snapshot::{snapshot_managed_asset_hashes, validate_snapshot_assets};
use crate::workspaces::assets::{asset_hash, normalized_asset_hash};
use crate::workspaces::{WorkspaceSummary, validate_workspace_name, workspace_role};
use crate::{MAX_SHARED_ASSET_BYTES, MAX_SNAPSHOT_BYTES, WORKSPACE_UPLOAD_CHUNK_BYTES};

/// A stalled resumable upload is neither a workspace nor useful user data. It
/// expires after one day, and an account may keep only a small number in flight
/// so a valid token cannot reserve unbounded PostgreSQL/MinIO storage.
const MAX_ACTIVE_UPLOADS_PER_USER: i64 = 4;

async fn purge_expired_uploads(state: &AppState) -> ApiResult<()> {
    let expired: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM shared_workspace_upload WHERE expires_at <= now()",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not find expired workspace uploads".into()))?;
    for id in &expired {
        state.object_store.delete_prefix(&format!("staging/{id}/")).await.map_err(|_| {
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not remove expired staged workspace attachments".into())
        })?;
    }
    if !expired.is_empty() {
        sqlx::query("DELETE FROM shared_workspace_upload WHERE expires_at <= now()")
            .execute(&state.db)
            .await
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not remove expired workspace uploads".into()))?;
    }
    Ok(())
}

#[derive(Deserialize)]
pub(crate) struct StartWorkspaceUpload {
    name: Option<String>,
    workspace_id: Option<Uuid>,
    expected_revision: Option<i64>,
    total_bytes: i64,
}

#[derive(Serialize)]
pub(crate) struct WorkspaceUploadSession {
    id: Uuid,
    chunk_bytes: usize,
}

/// Begins a resumable binary snapshot transfer. Creation and replacement use
/// the same private staging tables; authorization is repeated at completion.
pub(crate) async fn start_workspace_upload(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(input): Json<StartWorkspaceUpload>,
) -> ApiResult<(StatusCode, Json<WorkspaceUploadSession>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    purge_expired_uploads(&state).await?;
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
    // Serialize session admission per account. A plain count without this lock
    // races when one client opens several connections at once.
    let mut tx = state.db.begin().await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not start workspace upload".into()))?;
    sqlx::query("SELECT id FROM app_user WHERE id=$1 FOR UPDATE")
        .bind(user.sub)
        .execute(&mut *tx)
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not lock workspace upload account".into()))?;
    let active: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM shared_workspace_upload WHERE user_id=$1 AND expires_at > now()")
        .bind(user.sub)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not count workspace uploads".into()))?;
    if active >= MAX_ACTIVE_UPLOADS_PER_USER {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many active workspace uploads; complete or wait for one to expire".into()));
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO shared_workspace_upload (id,user_id,workspace_id,workspace_name,expected_revision,total_bytes) VALUES ($1,$2,$3,$4,$5,$6)")
        .bind(id).bind(user.sub).bind(input.workspace_id).bind(input.name.map(|n| n.trim().to_string())).bind(input.expected_revision).bind(input.total_bytes).execute(&mut *tx).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not start workspace upload".into()))?;
    tx.commit().await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not start workspace upload".into()))?;
    Ok((
        StatusCode::CREATED,
        Json(WorkspaceUploadSession {
            id,
            chunk_bytes: WORKSPACE_UPLOAD_CHUNK_BYTES,
        }),
    ))
}

pub(crate) async fn upload_workspace_chunk(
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
        sqlx::query_scalar("SELECT user_id FROM shared_workspace_upload WHERE id=$1 AND expires_at > now()")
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

/// Stages an object for a new workspace upload. It is not visible through the
/// workspace manifest and cannot be read by another member; completion moves
/// only the hashes referenced by the submitted snapshot into the new workspace.
pub(crate) async fn put_workspace_upload_asset(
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
        sqlx::query_scalar("SELECT user_id FROM shared_workspace_upload WHERE id=$1 AND expires_at > now()")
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
    // Staged objects are private to this upload session (keyed by its UUID) and
    // S3 PUTs are atomic, so the temporary-file dance from the volume era is gone.
    let key = crate::storage::ObjectStore::staging_key(upload_id, hash);
    state
        .object_store
        .put_object(&key, body.to_vec(), "application/octet-stream")
        .await
        .map_err(|error| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not stage workspace attachment: {error}"),
            )
        })?;
    sqlx::query("INSERT INTO shared_workspace_upload_asset (upload_id,sha256,byte_len) VALUES ($1,$2,$3) ON CONFLICT (upload_id,sha256) DO NOTHING")
        .bind(upload_id).bind(hash).bind(body.len() as i64).execute(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save staged attachment manifest".into()))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn complete_workspace_upload(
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
    let upload: Option<(Option<Uuid>, Option<String>, Option<i64>, i64)> = sqlx::query_as("SELECT workspace_id,workspace_name,expected_revision,total_bytes FROM shared_workspace_upload WHERE id=$1 AND user_id=$2 AND expires_at > now() FOR UPDATE")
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
            // `get_object` also reads the legacy `.staging/` volume, so uploads
            // started before the migration still complete cleanly.
            let key = crate::storage::ObjectStore::staging_key(id, hash);
            let bytes = state.object_store.get_object(&key).await.map_err(|_| bad("a staged attachment is missing"))?;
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
        for hash in &asset_hashes {
            let source = crate::storage::ObjectStore::staging_key(id, hash);
            let destination = crate::storage::ObjectStore::workspace_key(workspace_id, hash);
            state.object_store.copy_object(&source, &destination).await.map_err(|_| {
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
