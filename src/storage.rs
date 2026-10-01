//! MinIO (S3-compatible) object storage for workspace attachment objects.
//!
//! Objects keep their content-addressed identity (`<workspace>/<sha256>`); this
//! module swaps the durable backend from the service volume to a private bucket
//! and adds short-lived presigned URLs so browsers can upload and download
//! bytes directly with MinIO instead of routing them through the API process.
//! Credentials never leave the server: only signed, object-scoped, expiring
//! URLs are handed to clients.

use std::{env, path::PathBuf, sync::Arc, time::Duration};

use aws_credential_types::Credentials;
use aws_sdk_s3::{
    Client,
    error::SdkError,
    presigning::PresigningConfig,
    primitives::ByteStream,
    types::{Delete, ObjectIdentifier},
};
use aws_types::region::Region;
use sqlx::PgPool;
use uuid::Uuid;

/// Errors handlers can turn into user-visible API responses.
#[derive(Debug)]
pub enum ObjectError {
    /// The object does not exist in the bucket (and no legacy copy exists).
    NotFound,
    /// Network failure, credential rejection, or a storage fault.
    Failed(String),
}

impl std::fmt::Display for ObjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "object not found in storage"),
            Self::Failed(detail) => write!(f, "object store failure: {detail}"),
        }
    }
}

impl std::error::Error for ObjectError {}

/// Maps a per-operation SDK error onto the two user-visible outcomes. The root
/// `aws_sdk_s3::Error` enum carries typed variants for the service errors we
/// care about, so classification does not depend on display strings.
fn classify<E>(error: SdkError<E>) -> ObjectError
where
    SdkError<E>: Into<aws_sdk_s3::Error>,
{
    // `.into()` uses the bound directly; `Error::from` would require rustc to
    // invert the blanket From/Into impl, which it does not do for generic bounds.
    let error: aws_sdk_s3::Error = error.into();
    match &error {
        aws_sdk_s3::Error::NoSuchKey(_) | aws_sdk_s3::Error::NotFound(_) => ObjectError::NotFound,
        _ => ObjectError::Failed(error.to_string()),
    }
}

/// Classifies a `create_bucket` failure; `None` means the bucket already exists
/// (ours or another account's), which is fine for idempotent startup.
fn classify_create_bucket<E>(error: SdkError<E>) -> Option<ObjectError>
where
    SdkError<E>: Into<aws_sdk_s3::Error> + std::fmt::Debug,
{
    let details = format!("{error:?}");
    let error: aws_sdk_s3::Error = error.into();
    match &error {
        aws_sdk_s3::Error::BucketAlreadyExists(_) | aws_sdk_s3::Error::BucketAlreadyOwnedByYou(_) => None,
        _ => Some(ObjectError::Failed(details)),
    }
}

/// One object in the bucket, as reported by a listing.
#[derive(Debug)]
pub struct ObjectInfo {
    pub key: String,
    pub size: i64,
    pub last_modified: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone)]
pub struct ObjectStoreConfig {
    /// Server-to-MinIO endpoint on the private network (e.g. `http://minio:9000`).
    pub internal_endpoint: String,
    /// Browser-reachable base URL used to mint presigned URLs
    /// (e.g. `https://s3.taskitty.urage.net`).
    pub public_endpoint: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    pub bucket: String,
    /// Legacy filesystem root kept readable during the migration window so
    /// objects not yet copied into the bucket remain downloadable.
    pub legacy_root: Option<PathBuf>,
}

impl ObjectStoreConfig {
    /// Reads `MINIO_*` (and the optional legacy `TASKITTY_ASSET_ROOT`) from the
    /// process environment. The MinIO settings are mandatory: attachment bytes
    /// no longer have a local-only home.
    pub fn from_env() -> Result<Self, String> {
        let require = |name: &str| -> Result<String, String> {
            env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("{name} is required"))
        };
        Ok(Self {
            internal_endpoint: require("MINIO_ENDPOINT")?,
            public_endpoint: require("MINIO_PUBLIC_ENDPOINT")?,
            access_key: require("MINIO_ACCESS_KEY")?,
            secret_key: require("MINIO_SECRET_KEY")?,
            region: env::var("MINIO_REGION").unwrap_or_else(|_| "us-east-1".into()),
            bucket: env::var("MINIO_BUCKET").unwrap_or_else(|_| "taskitty-attachments".into()),
            // Unset keeps the historical default so existing deployments stay
            // readable while their volume is being migrated; set it to an empty
            // string once the migration has been verified.
            legacy_root: env::var("TASKITTY_ASSET_ROOT")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
                .or_else(|| Some(PathBuf::from("/var/lib/global-data-service/assets"))),
        })
    }
}

pub struct ObjectStore {
    /// Data-plane client: reads/writes objects on the private network.
    internal: Client,
    /// Presigning-only client whose URLs resolve in the browser.
    public: Client,
    bucket: String,
    legacy_root: Option<PathBuf>,
}

impl ObjectStore {
    pub fn new(config: &ObjectStoreConfig) -> Arc<Self> {
        let build = |endpoint: &str| {
            let conf = aws_sdk_s3::Config::builder()
                .behavior_version_latest()
                .region(Region::new(config.region.clone()))
                .credentials_provider(Credentials::from_keys(
                    config.access_key.as_str(),
                    config.secret_key.as_str(),
                    None::<String>,
                ))
                // MinIO expects path-style requests (`/bucket/key`). Without
                // this, S3 may prepend the bucket to the hostname, which
                // breaks Docker DNS names and MinIO's public endpoint.
                .endpoint_url(endpoint)
                .force_path_style(true)
                .build();
            Client::from_conf(conf)
        };
        Arc::new(Self {
            internal: build(&config.internal_endpoint),
            public: build(&config.public_endpoint),
            bucket: config.bucket.clone(),
            legacy_root: config.legacy_root.clone(),
        })
    }

    /// Stable object keys are derived only from a workspace UUID and a
    /// validated SHA-256 digest, so no user input can influence a path
    /// component (no traversal, no predictable attachment ids).
    pub fn workspace_key(workspace_id: Uuid, hash: &str) -> String {
        format!("{workspace_id}/{hash}")
    }

    pub fn staging_key(upload_id: Uuid, hash: &str) -> String {
        format!("staging/{upload_id}/{hash}")
    }

    /// Creates the private bucket on first start. MinIO configures CORS
    /// server-wide; its S3-compatible endpoint does not implement PutBucketCors.
    pub async fn ensure_bucket(&self) -> Result<(), ObjectError> {
        let head_error = match self
            .internal
            .head_bucket()
            .bucket(self.bucket.as_str())
            .send()
            .await
        {
            Ok(_) => return Ok(()),
            Err(error) => format!("{error:?}"),
        };
        if let Err(error) = self
            .internal
            .create_bucket()
            .bucket(self.bucket.as_str())
            .send()
            .await
        {
            if let Some(failure) = classify_create_bucket(error) {
                return Err(ObjectError::Failed(format!(
                    "bucket {:?}: HEAD failed ({head_error}); create failed ({failure})",
                    self.bucket
                )));
            }
            self.internal
                .head_bucket()
                .bucket(self.bucket.as_str())
                .send()
                .await
                .map_err(|error| {
                    ObjectError::Failed(format!(
                        "bucket {:?} already exists but HEAD verification failed: {error:?}",
                        self.bucket
                    ))
                })?;
        }
        Ok(())
    }

    pub async fn put_object(&self, key: &str, bytes: Vec<u8>, content_type: &str) -> Result<(), ObjectError> {
        self.internal
            .put_object()
            .bucket(self.bucket.as_str())
            .key(key)
            .content_length(bytes.len() as i64)
            .content_type(content_type)
            .body(ByteStream::from(bytes))
            .send()
            .await
            .map_err(classify)?;
        Ok(())
    }

    /// Reads an object, falling back to the legacy volume during the migration
    /// window so objects not yet copied into the bucket stay downloadable.
    pub async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectError> {
        match self.internal.get_object().bucket(self.bucket.as_str()).key(key).send().await {
            Ok(output) => {
                // The SDK exposes the response body as a public field; take ownership so
                // the stream can be consumed by value (`ByteStream` is not `Clone`).
                let body = output.body;
                body.collect()
                    .await
                    .map(|bytes| bytes.to_vec())
                    .map_err(|error| ObjectError::Failed(error.to_string()))
            }
            Err(error) => match classify(error) {
                ObjectError::NotFound => self.legacy_read(key).await,
                failure => Err(failure),
            },
        }
    }

    async fn legacy_read(&self, key: &str) -> Result<Vec<u8>, ObjectError> {
        let Some(root) = &self.legacy_root else {
            return Err(ObjectError::NotFound);
        };
        // Staged objects live under `.staging/` on the volume but use a plain
        // `staging/` prefix in the bucket.
        let path = if let Some(rest) = key.strip_prefix("staging/") {
            root.join(".staging").join(rest)
        } else {
            root.join(key)
        };
        std::fs::read(&path).map_err(|_| ObjectError::NotFound)
    }

    /// `(byte_len, content_type)` when the object exists.
    pub async fn head_object(&self, key: &str) -> Result<Option<(i64, String)>, ObjectError> {
        match self.internal.head_object().bucket(self.bucket.as_str()).key(key).send().await {
            Ok(output) => Ok(Some((
                output.content_length().unwrap_or_default(),
                output.content_type().unwrap_or_default().to_string(),
            ))),
            Err(error) => match classify(error) {
                ObjectError::NotFound => Ok(None),
                failure => Err(failure),
            },
        }
    }

    pub async fn delete_object(&self, key: &str) -> Result<(), ObjectError> {
        self.internal
            .delete_object()
            .bucket(self.bucket.as_str())
            .key(key)
            .send()
            .await
            .map_err(classify)?;
        Ok(())
    }

    /// Copies an object inside the bucket (used to promote staged uploads).
    pub async fn copy_object(&self, source_key: &str, destination_key: &str) -> Result<(), ObjectError> {
        // The copy source is `/bucket/key` with the key URI-encoded; our keys
        // only contain `[0-9a-fA-F._/-]`, so encoding slashes suffices.
        let source = format!("{}/{}", self.bucket, source_key.replace('/', "%2F"));
        self.internal
            .copy_object()
            .bucket(self.bucket.as_str())
            .key(destination_key)
            .copy_source(source)
            .send()
            .await
            .map_err(classify)?;
        Ok(())
    }

    /// Lists every object under a prefix (empty prefix = whole bucket).
    pub async fn list_objects(&self, prefix: &str) -> Result<Vec<ObjectInfo>, ObjectError> {
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut builder = self.internal.list_objects_v2().bucket(self.bucket.as_str());
            if !prefix.is_empty() {
                builder = builder.prefix(prefix);
            }
            if let Some(token) = &token {
                builder = builder.continuation_token(token.clone());
            }
            let page = builder.send().await.map_err(classify)?;
            for entry in page.contents() {
                objects.push(ObjectInfo {
                    key: entry.key().map(String::from).unwrap_or_default(),
                    size: entry.size().unwrap_or_default(),
                    // `aws-smithy-types` is compiled without its chrono feature,
                    // so convert through the epoch fields instead of `to_chrono`.
                    last_modified: entry.last_modified().and_then(|stamp| {
                        chrono::DateTime::<chrono::Utc>::from_timestamp(stamp.secs(), stamp.subsec_nanos())
                    }),
                });
            }
            if !page.is_truncated().unwrap_or(false) {
                break;
            }
            token = page.next_continuation_token().map(String::from);
        }
        Ok(objects)
    }

    /// Deletes every object under a prefix (workspace deletion, staging cleanup).
    pub async fn delete_prefix(&self, prefix: &str) -> Result<usize, ObjectError> {
        let objects = self.list_objects(prefix).await?;
        let mut deleted = 0usize;
        for chunk in objects.chunks(1000) {
            let identifiers = chunk
                .iter()
                .map(|entry| ObjectIdentifier::builder().key(entry.key.clone()).build())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| ObjectError::Failed(error.to_string()))?;
            let delete = Delete::builder()
                .set_objects(Some(identifiers))
                .quiet(true)
                .build()
                .map_err(|error| ObjectError::Failed(error.to_string()))?;
            self.internal
                .delete_objects()
                .bucket(self.bucket.as_str())
                .delete(delete)
                .send()
                .await
                .map_err(classify)?;
            deleted += chunk.len();
        }
        Ok(deleted)
    }

    /// Short-lived presigned PUT for a browser to upload one object directly.
    /// The content type and length are locked into the signature, so the
    /// browser cannot substitute different metadata or bytes than declared.
    pub async fn presigned_put_url(
        &self,
        key: &str,
        content_type: &str,
        byte_len: i64,
        ttl: Duration,
    ) -> Result<String, ObjectError> {
        let config = PresigningConfig::expires_in(ttl)
            .map_err(|error| ObjectError::Failed(error.to_string()))?;
        let signed = self
            .public
            .put_object()
            .bucket(self.bucket.as_str())
            .key(key)
            .content_type(content_type)
            .content_length(byte_len)
            .presigned(config)
            .await
            .map_err(classify)?;
        Ok(signed.uri().to_string())
    }

    /// Short-lived presigned GET for a browser download. The disposition is
    /// signed into the URL so MinIO serves the attachment with its stored name.
    pub async fn presigned_get_url(
        &self,
        key: &str,
        content_disposition: Option<&str>,
        ttl: Duration,
    ) -> Result<String, ObjectError> {
        let config = PresigningConfig::expires_in(ttl)
            .map_err(|error| ObjectError::Failed(error.to_string()))?;
        let mut builder = self.public.get_object().bucket(self.bucket.as_str()).key(key);
        if let Some(disposition) = content_disposition {
            builder = builder.response_content_disposition(disposition);
        }
        let signed = builder.presigned(config).await.map_err(classify)?;
        Ok(signed.uri().to_string())
    }
}


/// One-shot migration of the legacy filesystem volume into the bucket.
/// Digest-verified and idempotent: objects already present in the bucket with a
/// matching size are counted, not re-uploaded. Staging directories are left
/// alone (they belong to in-flight desktop uploads).
pub async fn run_asset_migration(
    store: &ObjectStore,
    db: &PgPool,
    legacy_root: &std::path::Path,
) -> Result<(), String> {
    store.ensure_bucket().await.map_err(|error| error.to_string())?;
    let mut migrated = 0i64;
    let mut existing = 0i64;
    let mut failed = 0i64;
    let mut bytes_migrated = 0u64;

    if legacy_root.is_dir() {
        for entry in std::fs::read_dir(legacy_root).map_err(|error| format!("could not read {:?}: {error}", legacy_root))? {
            let entry = entry.map_err(|error| error.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".staging" {
                println!("skipping .staging (in-flight uploads are not migrated)");
                continue;
            }
            let Ok(workspace_id) = Uuid::parse_str(&name) else {
                println!("skipping non-workspace entry {:?}", name);
                continue;
            };
            for file in std::fs::read_dir(entry.path()).map_err(|error| error.to_string())? {
                let file = file.map_err(|error| error.to_string())?;
                let hash = file.file_name().to_string_lossy().into_owned();
                if !crate::workspaces::assets::is_valid_asset_hash(&hash) {
                    println!("skipping invalid object name {workspace_id}/{hash:?}");
                    failed += 1;
                    continue;
                }
                let bytes = match std::fs::read(file.path()) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        println!("could not read {workspace_id}/{hash}: {error}");
                        failed += 1;
                        continue;
                    }
                };
                if crate::workspaces::assets::asset_hash(&bytes) != hash {
                    println!("INTEGRITY FAILURE: {workspace_id}/{hash} does not match its digest; not uploaded");
                    failed += 1;
                    continue;
                }
                let key = ObjectStore::workspace_key(workspace_id, &hash);
                match store.head_object(&key).await.map_err(|error| error.to_string())? {
                    Some((length, _)) if length == bytes.len() as i64 => existing += 1,
                    _ => {
                        store.put_object(&key, bytes.clone(), "application/octet-stream").await.map_err(|error| format!("{workspace_id}/{hash}: {error}"))?;
                        migrated += 1;
                        bytes_migrated += bytes.len() as u64;
                    }
                }
            }
        }
    } else {
        println!("legacy asset root {:?} does not exist; nothing to migrate", legacy_root);
    }


    // Report manifest rows whose object is neither in the bucket nor on disk.
    let objects = store.list_objects("").await.map_err(|error| error.to_string())?;
    let present: std::collections::HashSet<String> = objects.iter().map(|entry| entry.key.clone()).collect();
    let missing: Vec<(Uuid, String)> = sqlx::query_as("SELECT workspace_id,sha256 FROM shared_workspace_asset")
        .fetch_all(db)
        .await
        .map_err(|error| format!("could not load asset manifest: {error}"))?;
    for (workspace_id, hash) in &missing {
        let key = ObjectStore::workspace_key(*workspace_id, hash);
        if !present.contains(&key) && !legacy_root.join(workspace_id.to_string()).join(hash).exists() {
            println!("WARNING: manifest row {workspace_id}/{hash} has no object anywhere");
        }
    }

    println!(
        "migration complete: {migrated} objects ({bytes_migrated} bytes) uploaded, {existing} already present, {failed} failed"
    );
    Ok(())
}

/// Reconciles the bucket with the PostgreSQL manifest. Orphaned objects (no
/// manifest row, including abandoned staging uploads) and stale manifest rows
/// (object missing) are reported; with `delete_orphans` they are removed after
/// a 24-hour grace period so an in-flight upload is never yanked out from under
/// its client.
pub async fn run_reconciliation(
    store: &ObjectStore,
    db: &PgPool,
    delete_orphans: bool,
) -> Result<(), String> {
    let objects = store.list_objects("").await.map_err(|error| error.to_string())?;
    let manifest_rows: Vec<(Uuid, String)> = sqlx::query_as("SELECT workspace_id,sha256 FROM shared_workspace_asset")
        .fetch_all(db)
        .await
        .map_err(|error| format!("could not load asset manifest: {error}"))?;
    let manifest_keys: std::collections::HashSet<String> =
        manifest_rows.iter().map(|(id, hash)| ObjectStore::workspace_key(*id, hash)).collect();
    let bucket_keys: std::collections::HashSet<&str> = objects.iter().map(|entry| entry.key.as_str()).collect();

    let grace_cutoff = chrono::Utc::now() - chrono::Duration::hours(24);
    let mut orphans = 0i64;
    let mut removed_orphans = 0i64;
    for object in &objects {
        let is_orphan = object.key.starts_with("staging/") || !manifest_keys.contains(&object.key);
        if !is_orphan {
            continue;
        }
        orphans += 1;
        let stale = object.last_modified.map(|stamp| stamp < grace_cutoff).unwrap_or(true);
        if delete_orphans && stale {
            store.delete_object(&object.key).await.map_err(|error| error.to_string())?;
            removed_orphans += 1;
        } else {
            println!("orphan: {} ({} bytes)", object.key, object.size);
        }
    }

    let mut stale_rows = 0i64;
    for (workspace_id, hash) in &manifest_rows {
        if !bucket_keys.contains(ObjectStore::workspace_key(*workspace_id, hash).as_str()) {
            stale_rows += 1;
            if delete_orphans {
                sqlx::query("DELETE FROM shared_workspace_asset WHERE workspace_id=$1 AND sha256=$2")
                    .bind(workspace_id)
                    .bind(hash)
                    .execute(db)
                    .await
                    .map_err(|error| format!("could not remove stale manifest row: {error}"))?;
            } else {
                println!("stale manifest row (object missing): {workspace_id}/{hash}");
            }
        }
    }

    println!(
        "reconciliation complete: {orphans} orphaned objects ({removed_orphans} removed), {stale_rows} stale manifest rows",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn object_keys_are_stable_and_uninfluenced_by_user_input() {
        let workspace = Uuid::new_v4();
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(ObjectStore::workspace_key(workspace, hash), format!("{workspace}/{hash}"));
        let upload = Uuid::new_v4();
        assert_eq!(ObjectStore::staging_key(upload, hash), format!("staging/{upload}/{hash}"));
    }

    #[test]
    fn sha256_digest_helper_matches_known_value() {
        // Same digest the asset routes verify against.
        let bytes = b"taskitty attachment";
        assert_eq!(format!("{:x}", Sha256::digest(bytes)), crate::workspaces::assets::asset_hash(bytes));
    }
}

