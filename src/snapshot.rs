//! Workspace snapshot decoding and managed-attachment inspection.
//!
//! Snapshots are Taskitty SQLite databases stored in PostgreSQL; these helpers
//! validate incoming bytes and inspect the attachment keys a snapshot promises
//! before it may replace an existing workspace.

use std::collections::HashSet;

use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use sqlx::PgPool;
use uuid::Uuid;

use crate::MAX_SNAPSHOT_BYTES;
use crate::error::{ApiError, ApiResult, bad};

pub(crate) fn decode_snapshot(encoded: &str) -> ApiResult<Vec<u8>> {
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
pub(crate) fn snapshot_managed_asset_hashes(snapshot: &[u8]) -> ApiResult<HashSet<String>> {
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

pub(crate) async fn validate_snapshot_assets(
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
