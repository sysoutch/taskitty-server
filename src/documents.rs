//! Per-user JSON document storage endpoints.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::AppState;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad};

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct Document {
    id: Uuid,
    collection: String,
    data: Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Deserialize)]
pub(crate) struct NewDocument {
    collection: String,
    data: Value,
}

#[derive(Deserialize)]
pub(crate) struct ReplaceDocument {
    data: Value,
}

pub(crate) async fn create_document(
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

pub(crate) async fn list_documents(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> ApiResult<Json<Vec<Document>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let documents = sqlx::query_as("SELECT id,collection,data,created_at,updated_at FROM document WHERE owner_id=$1 ORDER BY updated_at DESC LIMIT 100").bind(user.sub).fetch_all(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not list documents".into()))?;
    Ok(Json(documents))
}

pub(crate) async fn replace_document(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<ReplaceDocument>,
) -> ApiResult<Json<Document>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    let document = sqlx::query_as("UPDATE document SET data=$1,updated_at=now() WHERE id=$2 AND owner_id=$3 RETURNING id,collection,data,created_at,updated_at").bind(input.data).bind(id).bind(user.sub).fetch_optional(&state.db).await.map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not update document".into()))?.ok_or(ApiError(StatusCode::NOT_FOUND, "document not found".into()))?;
    Ok(Json(document))
}

pub(crate) async fn delete_document(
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
