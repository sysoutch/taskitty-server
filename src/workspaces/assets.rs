//! Content-addressed attachment storage for shared workspaces.
//!
//! Objects live on the service volume under `<asset_root>/<workspace>/` keyed
//! by their SHA-256 digest; the PostgreSQL manifest records which hashes belong
//! to a workspace before any client may reference them in a snapshot.

use std::path::PathBuf;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::AppState;
use crate::MAX_SHARED_ASSET_BYTES;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad, forbidden};
use crate::workspaces::workspace_role;

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct SharedAsset {
    sha256: String,
    byte_len: i64,
}

pub(crate) fn normalized_asset_hash(value: &str) -> ApiResult<&str> {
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

pub(crate) fn asset_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn asset_path(root: &std::path::Path, workspace_id: Uuid, hash: &str) -> PathBuf {
    // `hash` is validated before this function is reached, so no user input can
    // influence a filesystem component other than a UUID or canonical digest.
    root.join(workspace_id.to_string()).join(hash)
}

pub(crate) fn upload_asset_path(root: &std::path::Path, upload_id: Uuid, hash: &str) -> PathBuf {
    root.join(".staging").join(upload_id.to_string()).join(hash)
}

/// Lists attachment objects that were safely uploaded for this workspace. The
/// manifest is intentionally separate from the SQLite snapshot until clients
/// implement manifest-aware snapshot commits; that rollout avoids deleting or
/// treating legacy embedded BLOBs as external objects prematurely.
pub(crate) async fn list_shared_workspace_assets(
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
pub(crate) async fn put_shared_workspace_asset(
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

pub(crate) async fn get_shared_workspace_asset(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_asset_hashes_are_canonical_and_integrity_checked() {
        let hash = asset_hash(b"taskitty attachment");
        assert_eq!(hash.len(), 64);
        assert_eq!(normalized_asset_hash(&hash).unwrap(), hash);
        assert!(normalized_asset_hash(&hash.to_ascii_uppercase()).is_err());
        assert!(normalized_asset_hash("../not-a-hash").is_err());
        assert!(normalized_asset_hash("f00d").is_err());
    }
}
