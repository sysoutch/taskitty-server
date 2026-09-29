//! Workspace membership management. Only a workspace owner may add, change or
//! remove members; ownership itself is never transferable through these routes.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::AppState;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad};
use crate::workspaces::{require_workspace_owner, workspace_role};

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct WorkspaceMember {
    user_id: Uuid,
    email: String,
    role: String,
}

#[derive(Deserialize)]
pub(crate) struct AddWorkspaceMember {
    email: String,
    role: String,
}

#[derive(Deserialize)]
pub(crate) struct ChangeWorkspaceMemberRole {
    role: String,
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

pub(crate) async fn list_workspace_members(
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

pub(crate) async fn add_workspace_member(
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

/// Changes a member's role. Owners are protected by the `role <> 'owner'`
/// guard: ownership can only ever be created when the workspace is made.
pub(crate) async fn change_workspace_member_role(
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
    )
    .bind(role)
    .bind(id)
    .bind(user_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not update workspace member".into(),
        )
    })?
    .ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "member not found or is the workspace owner".into(),
        )
    })?;
    Ok(Json(member))
}

/// Removes a member. The same guard keeps the last owner from being deleted
/// through this route, which would orphan the workspace.
pub(crate) async fn remove_workspace_member(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    require_workspace_owner(&state.db, id, user.sub).await?;
    let result = sqlx::query(
        "DELETE FROM shared_workspace_member WHERE workspace_id=$1 AND user_id=$2 AND role <> 'owner'",
    )
    .bind(id)
    .bind(user_id)
    .execute(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not remove workspace member".into(),
        )
    })?;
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
    fn membership_roles_do_not_allow_ownership_transfer() {
        assert_eq!(validate_member_role(" editor ").unwrap(), "editor");
        assert_eq!(validate_member_role("VIEWER").unwrap(), "viewer");
        assert!(validate_member_role("owner").is_err());
        assert!(validate_member_role("admin").is_err());
    }
}
