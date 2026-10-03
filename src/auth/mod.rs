//! JWT bearer tokens and account authentication.

pub mod accounts;

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
};
use axum::http::{HeaderMap, StatusCode, header};
use chrono::{Duration, Utc};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::AppState;
use crate::error::{ApiError, ApiResult, bad};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Claims {
    pub sub: Uuid,
    pub role: String,
    /// Incremented on password reset to revoke all older bearer tokens.
    pub session_version: i64,
    pub exp: usize,
}

fn token_for(id: Uuid, role: String, session_version: i64, secret: &str) -> ApiResult<String> {
    let exp = (Utc::now() + Duration::hours(12)).timestamp() as usize;
    encode(
        &Header::default(),
        &Claims { sub: id, role, session_version, exp },
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create token".into(),
        )
    })
}

pub(crate) fn authenticated(headers: &HeaderMap, secret: &str) -> ApiResult<Claims> {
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

const MAX_LOGIN_FAILURES: u8 = 8;
/// Login throttling is persisted so concurrent service instances enforce one
/// limit. It is keyed by normalized account identity rather than an untrusted
/// forwarding header: the proxy must implement any IP-level policy itself.
async fn login_allowed(state: &AppState, email: &str) -> ApiResult<bool> {
    let allowed: Option<bool> = sqlx::query_scalar(
        "SELECT failures < $2 OR window_started <= now() - interval '5 minutes' FROM login_failure WHERE email=$1",
    )
    .bind(email)
    .bind(i16::from(MAX_LOGIN_FAILURES))
    .fetch_optional(&state.db)
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not check sign-in limit".into()))?;
    Ok(allowed.unwrap_or(true))
}

async fn record_login_failure(state: &AppState, email: &str) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO login_failure (email, window_started, failures, updated_at) \
         SELECT $1, now(), 1, now() WHERE EXISTS (SELECT 1 FROM app_user WHERE email=$1) \
         ON CONFLICT (email) DO UPDATE SET \
           failures=CASE WHEN login_failure.window_started <= now() - interval '5 minutes' THEN 1 ELSE login_failure.failures + 1 END, \
           window_started=CASE WHEN login_failure.window_started <= now() - interval '5 minutes' THEN now() ELSE login_failure.window_started END, \
           updated_at=now()",
    )
    .bind(email)
    .execute(&state.db)
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not record sign-in failure".into()))?;
    Ok(())
}

async fn clear_login_failures(state: &AppState, email: &str) -> ApiResult<()> {
    sqlx::query("DELETE FROM login_failure WHERE email=$1")
        .bind(email)
        .execute(&state.db)
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not clear sign-in failures".into()))?;
    Ok(())
}

/// Shared credential policy for registration and the maintenance password
/// reset: a plausible address plus a password long enough to make offline
/// brute force uneconomic even if the hash store were leaked.
fn validate_credentials(email: &str, password: &str) -> ApiResult<()> {
    if !email.contains('@') || email.len() > 320 {
        return Err(bad("a valid email is required"));
    }
    if password.len() < 12 {
        return Err(bad("password must be at least 12 characters"));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_carry_the_persisted_session_version() {
        let secret = "a session-test secret that exceeds thirty-two bytes";
        let id = Uuid::new_v4();
        let token = token_for(id, "member".into(), 7, secret).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        let claims = authenticated(&headers, secret).unwrap();
        assert_eq!(claims.sub, id);
        assert_eq!(claims.session_version, 7);
    }
}
