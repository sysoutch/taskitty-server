//! Account registration and sign-in endpoints. Credential policy lives in the
//! parent module (`validate_credentials`, `password_hash`) so the maintenance
//! password reset reuses exactly the same rules as new accounts.

use std::io::Read;

use argon2::password_hash::{PasswordHash, PasswordVerifier};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::AppState;
use crate::error::{ApiError, ApiResult, forbidden};

use super::{
    Argon2, clear_login_failures, login_allowed, password_hash, record_login_failure, token_for,
    validate_credentials,
};

#[derive(Deserialize)]
pub(crate) struct Register {
    email: String,
    password: String,
}

#[derive(Deserialize)]
pub(crate) struct Login {
    email: String,
    password: String,
}

#[derive(Serialize)]
pub(crate) struct TokenResponse {
    token: String,
}

/// Creates an account and immediately returns a signed-in session. Disabled at
/// runtime when the operator sets `REGISTRATION_ENABLED=false`.
pub(crate) async fn register(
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
                token: token_for(id, "member".into(), 0, &state.jwt_secret)?,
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

/// Verifies credentials and returns a fresh session token. Failed attempts are
/// counted per email address; after too many in a short window the endpoint
/// answers `429` without revealing which part of the credential was wrong.
pub(crate) async fn login(
    State(state): State<AppState>,
    Json(input): Json<Login>,
) -> ApiResult<Json<TokenResponse>> {
    let email = input.email.trim().to_ascii_lowercase();
    if !login_allowed(&state, &email).await? {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed sign-in attempts; try again in a few minutes".into(),
        ));
    }
    let row: Option<(Uuid, String, String, i64)> =
        sqlx::query_as("SELECT id,password_hash,role,session_version FROM app_user WHERE email=lower($1)")
            .bind(&email)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load user".into(),
                )
            })?;
    let Some((id, hash, role, session_version)) = row else {
        record_login_failure(&state, &email).await?;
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
        record_login_failure(&state, &email).await?;
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid email or password".into(),
        ));
    }
    clear_login_failures(&state, &email).await?;
    Ok(Json(TokenResponse {
        token: token_for(id, role, session_version, &state.jwt_secret)?,
    }))
}

/// Privileged maintenance path used only by the container command, never an
/// HTTP route. The caller must already have SSH/Docker access to the server.
pub(crate) async fn reset_password_from_stdin(db: &PgPool, email: &str) -> Result<(), String> {
    let mut password = String::new();
    std::io::stdin()
        .read_to_string(&mut password)
        .map_err(|error| format!("could not read replacement password: {error}"))?;
    let password = password.trim_end_matches(['\r', '\n']);
    validate_credentials(email, password).map_err(|error| error.1)?;
    let hash = password_hash(password).map_err(|error| error.1)?;
    let changed = sqlx::query("UPDATE app_user SET password_hash=$1,session_version=session_version+1 WHERE email=lower($2)")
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
