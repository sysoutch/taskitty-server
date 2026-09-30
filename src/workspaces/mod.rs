//! Online workspace lifecycle: creation, snapshot reads and replacement,
//! deletion, plus the membership role checks shared by every other workspace
//! submodule.

pub mod attachments;
pub mod assets;
pub mod board_api;
pub mod members;
pub mod shared;
pub mod uploads;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::AppState;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad, forbidden};
use crate::snapshot::{decode_snapshot, snapshot_managed_asset_hashes, validate_snapshot_assets};

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct WorkspaceSummary {
    id: Uuid,
    name: String,
    revision: i64,
    role: String,
    owner_id: Uuid,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
}

#[derive(Serialize)]
pub(crate) struct WorkspaceSnapshot {
    id: Uuid,
    name: String,
    revision: i64,
    snapshot_base64: String,
}

#[derive(Deserialize)]
pub(crate) struct CreateWorkspace {
    name: String,
    snapshot_base64: String,
}

#[derive(Deserialize)]
pub(crate) struct ReplaceWorkspaceSnapshot {
    expected_revision: i64,
    snapshot_base64: String,
    #[serde(default)]
    force: bool,
}

pub(crate) fn validate_workspace_name(name: &str) -> ApiResult<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(bad("workspace name must be 1 to 120 characters"));
    }
    Ok(name)
}

pub(crate) async fn workspace_role(
    db: &PgPool,
    workspace_id: Uuid,
    user_id: Uuid,
) -> ApiResult<String> {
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

pub(crate) async fn require_workspace_owner(
    db: &PgPool,
    workspace_id: Uuid,
    user_id: Uuid,
) -> ApiResult<()> {
    if workspace_role(db, workspace_id, user_id).await? == "owner" {
        Ok(())
    } else {
        Err(forbidden("only a workspace owner can manage members"))
    }
}

/// Creates an online workspace from an explicit local SQLite snapshot. The
/// creator is inserted as its immutable first owner in the same transaction.
pub(crate) async fn create_workspace(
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

pub(crate) async fn list_workspaces(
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

pub(crate) async fn get_workspace_snapshot(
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

pub(crate) async fn replace_workspace_snapshot(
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
/// keys cascade memberships and abandoned upload sessions, attachment objects are
/// removed from the bucket (and any legacy volume copy), while every local SQLite
/// source/cache remains on the user's device as a recoverable backup.
pub(crate) async fn delete_workspace(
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
        // The database rows cascade away; now drop the workspace's attachment
        // objects from the bucket and any copy still on the legacy volume. A
        // storage failure must not undo a successful deletion, so it is logged
        // and left to `reconcile-assets` rather than surfaced as an error.
        let prefix = format!("{id}/");
        if let Err(error) = state.object_store.delete_prefix(&prefix).await {
            tracing::warn!(workspace_id = %id, "could not delete workspace attachment objects: {error}");
        }
        let _ = std::fs::remove_dir_all(state.asset_root.join(id.to_string()));
        Ok(StatusCode::NO_CONTENT)
    }
}
