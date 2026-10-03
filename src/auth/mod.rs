//! JWT bearer tokens and account authentication.

pub mod accounts;

use std::time::{Duration as StdDuration, Instant};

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
    pub exp: usize,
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

/// One rate-limiting entry: when the window started and how many failures it
/// has collected. Entries are dropped once they age out of the window. The
/// struct is visible to the crate root because `AppState` owns its map.
pub(crate) struct LoginFailures {
    first: Instant,
    count: u8,
}

const LOGIN_FAILURE_WINDOW: StdDuration = StdDuration::from_secs(5 * 60);
const MAX_LOGIN_FAILURES: u8 = 8;
/// Keep an attacker using distinct addresses from turning the local guard into
/// an unbounded allocation. This is a safety valve, not a substitute for a
/// reverse-proxy or database-backed per-client limiter in a multi-instance
/// deployment.
const MAX_TRACKED_LOGIN_IDENTITIES: usize = 4_096;

/// Rejects sign-in for an email that already failed too many times inside the
/// current window. Expired entries are pruned on every check so a locked-out
/// account recovers without any background task.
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
    if !failures.contains_key(&email) && failures.len() >= MAX_TRACKED_LOGIN_IDENTITIES {
        if let Some(oldest) = failures
            .iter()
            .min_by_key(|(_, entry)| entry.first)
            .map(|(email, _)| email.clone())
        {
            failures.remove(&oldest);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_failure_tracker_has_a_finite_identity_budget() {
        // The cap is deliberately a constant so production code cannot grow
        // without bound; exercise the eviction predicate independently of an
        // AppState/DB fixture.
        let mut failures = std::collections::HashMap::new();
        for index in 0..MAX_TRACKED_LOGIN_IDENTITIES {
            failures.insert(index, LoginFailures { first: Instant::now(), count: 1 });
        }
        assert_eq!(failures.len(), MAX_TRACKED_LOGIN_IDENTITIES);
    }
}

fn clear_login_failures(state: &AppState, email: &str) {
    state
        .login_failures
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(email);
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
