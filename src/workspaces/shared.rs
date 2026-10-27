//! Read-only views of a shared workspace's boards for Android, plus the public
//! board payload builder and redaction used by both authenticated members and
//! anonymous public links.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::MAX_SHARED_TASK_IMAGE_BYTES;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad, forbidden};
use crate::workspaces::workspace_role;

#[derive(serde::Serialize, sqlx::FromRow)]
pub(crate) struct SharedBoard {
    id: i64,
    name: String,
}

/// Read-only board index for Android's shared-workspace mode. The SQLite file
/// remains authoritative; this deliberately exposes no raw snapshot bytes.
pub(crate) async fn shared_workspace_boards(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<SharedBoard>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let snapshot =
        snapshot.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!("taskitty-shared-{id}-{}.sqlite", Uuid::new_v4()));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Vec<SharedBoard>, rusqlite::Error> {
        let db = rusqlite::Connection::open(&temp)?;
        let mut statement = db.prepare("SELECT id,COALESCE(name,'Untitled') FROM board WHERE deleted=0 ORDER BY position,rowid")?;
        statement
            .query_map([], |row| {
                Ok(SharedBoard {
                    id: row.get(0)?,
                    name: row.get(1)?,
                })
            })?
            .collect()
    })();
    let _ = std::fs::remove_file(&temp);
    result.map(Json).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "shared workspace has an invalid Taskitty board database".into(),
        )
    })
}

pub(crate) async fn shared_workspace_board(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, board_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load shared workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!("taskitty-shared-{id}-{}.sqlite", Uuid::new_v4()));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Value, rusqlite::Error> {
        shared_board_payload(&rusqlite::Connection::open(&temp)?, board_id, false)
    })();
    let _ = std::fs::remove_file(&temp);
    result.map(Json).map_err(|error| {
        // `QueryReturnedNoRows` is the one expected reason a board read is a
        // 404. Mapping every SQLite error to 404 made schema/read failures in
        // an otherwise listed workspace look like a stale Android selection.
        if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
            ApiError(StatusCode::NOT_FOUND, "board not found in shared workspace".into())
        } else {
            tracing::error!(workspace_id = %id, board_id, error = %error, "could not read shared board snapshot");
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "shared workspace board snapshot could not be read".into())
        }
    })
}

/// A field-level Android edit. Only supplied fields are changed, which lets a
/// client retry safely when a concurrent edit touched different fields.
#[derive(Deserialize)]
pub(crate) struct SharedTaskPatch {
    expected_revision: i64,
    name: Option<String>,
    description: Option<String>,
    done: Option<bool>,
    doing: Option<bool>,
    on_hold: Option<bool>,
    due: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct SharedTaskCreate {
    expected_revision: i64,
    list_id: i64,
    name: String,
}

#[derive(Deserialize)]
pub(crate) struct SharedCommentCreate {
    expected_revision: i64,
    message: String,
}

fn shared_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Most attachment placeholders listed per task in a board payload.
const MAX_TASK_ATTACHMENT_PLACEHOLDERS: i64 = 24;

/// Builds Android's read-only task payload directly from the authoritative
/// SQLite snapshot. Keep IDs and other routing fields internal, but include
/// the task metadata people need to understand work away from their desktop.
///
/// `inline_images` embeds up to four small images (public boards render them
/// without an account). Otherwise tasks carry only attachment metadata — the
/// member downloads one through the authenticated per-attachment endpoint
/// after confirming, so a board pull never transfers attachment bytes.
pub(crate) fn shared_board_payload(
    db: &rusqlite::Connection,
    board_id: i64,
    inline_images: bool,
) -> Result<Value, rusqlite::Error> {
    let (name, description): (String, Option<String>) = db.query_row(
        "SELECT COALESCE(name,'Untitled'),description FROM board WHERE id=?1 AND deleted=0",
        [board_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut lists = Vec::new();
    let mut st = db.prepare("SELECT id,COALESCE(name,'Untitled') FROM list WHERE board_id=?1 AND deleted=0 ORDER BY position,rowid")?;
    for list in st.query_map([board_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })? {
        let (list_id, list_name) = list?;
        let mut tasks = Vec::new();
        let mut cards = db.prepare("SELECT id,COALESCE(name,'Untitled'),COALESCE(description,''),COALESCE(done,0),COALESCE(doing,0),COALESCE(onhold,0),COALESCE(due_datetime,'') FROM card WHERE list_id=?1 AND deleted=0 ORDER BY position,rowid")?;
        for card in cards.query_map([list_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, bool>(5)?,
                r.get::<_, String>(6)?,
            ))
        })? {
            let (card_id, card_name, card_description, done, doing, on_hold, due) = card?;
            let mut tag_query = db.prepare("SELECT COALESCE(t.name,''),COALESCE(t.color,'') FROM tag t JOIN card_tag ct ON ct.tag_id=t.id WHERE ct.card_id=?1 AND COALESCE(ct.deleted,0)=0 AND COALESCE(t.deleted,0)=0 ORDER BY t.rowid")?;
            let tags: Vec<Value> = tag_query
                .query_map([card_id], |r| {
                    Ok(json!({"name": r.get::<_, String>(0)?, "color": r.get::<_, String>(1)?}))
                })?
                .collect::<Result<_, _>>()?;
            let comment_count: i64 = db.query_row(
                "SELECT COUNT(*) FROM comment WHERE card_id=?1",
                [card_id],
                |r| r.get(0),
            )?;
            let mut task = json!({"id": card_id, "name": card_name, "description": card_description, "done": done, "doing": doing, "on_hold": on_hold, "due": due, "tags": tags, "comment_count": comment_count});
            if inline_images {
                let mut attachment_query = db.prepare("SELECT COALESCE(a.name,'Image'),a.file FROM attachment a JOIN card_attachment ca ON ca.attachment_id=a.id WHERE ca.card_id=?1 AND a.file IS NOT NULL ORDER BY CASE WHEN a.id=(SELECT coverAttachmentId FROM card WHERE id=?1) THEN 0 ELSE 1 END,ca.rowid")?;
                let images: Vec<Value> = attachment_query.query_map([card_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?
                    .filter_map(|row| row.ok())
                    .filter_map(|(name, bytes)| shared_image_mime(&bytes).filter(|_| bytes.len() <= MAX_SHARED_TASK_IMAGE_BYTES).map(|mime| json!({"name": name, "mime": mime, "data_base64": BASE64.encode(bytes)})))
                    .take(4)
                    .collect();
                task["images"] = json!(images);
            } else {
                task["attachments"] = json!(task_attachment_placeholders(db, card_id)?);
            }
            tasks.push(task);
        }
        lists.push(json!({"id": list_id, "name": list_name, "tasks": tasks}));
    }
    Ok(
        json!({"id": board_id, "name": name, "description": description.unwrap_or_default(), "lists": lists}),
    )
}

/// Metadata for a task's downloadable attachments, cover first: id, name,
/// size (known for embedded BLOBs; managed objects report null), and whether
/// it is an image and the cover. Only the first bytes of a BLOB are read to
/// recognise its format; URL-only attachments are not downloadable and skipped.
fn task_attachment_placeholders(
    db: &rusqlite::Connection,
    card_id: i64,
) -> Result<Vec<Value>, rusqlite::Error> {
    let mut query = db.prepare(
        "SELECT a.id,COALESCE(a.name,''),length(a.file),substr(a.file,1,16),                a.id IS (SELECT coverAttachmentId FROM card WHERE id=?1)          FROM attachment a JOIN card_attachment ca ON ca.attachment_id=a.id          WHERE ca.card_id=?1 AND (a.file IS NOT NULL OR a.filePath LIKE 'taskitty-assets/%')          ORDER BY CASE WHEN a.id IS (SELECT coverAttachmentId FROM card WHERE id=?1) THEN 0 ELSE 1 END,ca.rowid          LIMIT ?2",
    )?;
    let rows = query.query_map(rusqlite::params![card_id, MAX_TASK_ATTACHMENT_PLACEHOLDERS], |r| {
        let id: i64 = r.get(0)?;
        let name: String = r.get(1)?;
        let byte_len: Option<i64> = r.get(2)?;
        let head: Option<Vec<u8>> = r.get(3)?;
        let cover: bool = r.get(4)?;
        let image = match &head {
            Some(head) => shared_image_mime(head).is_some(),
            None => name_looks_like_image(&name),
        };
        let name = if name.trim().is_empty() { format!("Attachment {id}") } else { name };
        Ok(json!({"id": id, "name": name, "byte_len": byte_len, "image": image, "cover": cover}))
    })?;
    rows.collect()
}

fn name_looks_like_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Minimal task shape used for shared editing and conflict checks. Attachments,
/// tags and comments remain available through the board payload after a pull.
fn shared_task_payload(db: &rusqlite::Connection, task_id: i64) -> Result<Value, rusqlite::Error> {
    db.query_row(
        "SELECT id,list_id,COALESCE(name,'Untitled'),COALESCE(description,''),COALESCE(done,0),COALESCE(doing,0),COALESCE(onhold,0),COALESCE(due_datetime,'') FROM card WHERE id=?1 AND deleted=0",
        [task_id],
        |r| Ok(json!({"id": r.get::<_, i64>(0)?, "list_id": r.get::<_, i64>(1)?, "name": r.get::<_, String>(2)?, "description": r.get::<_, String>(3)?, "done": r.get::<_, bool>(4)?, "doing": r.get::<_, bool>(5)?, "on_hold": r.get::<_, bool>(6)?, "due": r.get::<_, String>(7)?})),
    )
}

fn shared_task_comments(
    db: &rusqlite::Connection,
    task_id: i64,
) -> Result<Vec<Value>, rusqlite::Error> {
    let mut statement = db.prepare(
        "SELECT id,COALESCE(message,''),COALESCE(added_datetime,'') FROM comment WHERE card_id=?1 ORDER BY added_datetime,rowid",
    )?;
    statement
        .query_map([task_id], |row| {
            Ok(json!({"id": row.get::<_, i64>(0)?, "message": row.get::<_, String>(1)?, "added_at": row.get::<_, String>(2)?}))
        })?
        .collect()
}

pub(crate) async fn shared_workspace_task_comments(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let row: Option<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT revision,snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let Some((revision, snapshot)) = row else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace not found".into(),
        ));
    };
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-comments-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Vec<Value>, rusqlite::Error> {
        let db = rusqlite::Connection::open(&temporary)?;
        db.query_row(
            "SELECT id FROM card WHERE id=?1 AND deleted=0",
            [task_id],
            |_| Ok(()),
        )?;
        shared_task_comments(&db, task_id)
    })();
    let _ = std::fs::remove_file(&temporary);
    let comments = result.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })?;
    Ok(Json(json!({"revision": revision, "comments": comments})))
}

pub(crate) async fn create_shared_workspace_task_comment(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
    Json(input): Json<SharedCommentCreate>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot add shared task comments"));
    }
    let message = input.message.trim();
    if input.expected_revision < 1 || message.is_empty() || message.len() > 5_000 {
        return Err(bad(
            "comment must be between 1 and 5000 characters and include expected_revision",
        ));
    }
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load shared workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-comment-create-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let created = (|| -> Result<(Vec<u8>, Value), rusqlite::Error> {
        let mut db = rusqlite::Connection::open(&temporary)?;
        let tx = db.transaction()?;
        tx.query_row(
            "SELECT id FROM card WHERE id=?1 AND deleted=0",
            [task_id],
            |_| Ok(()),
        )?;
        let added_at = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO comment (card_id,message,added_datetime) VALUES (?1,?2,?3)",
            rusqlite::params![task_id, message, added_at],
        )?;
        let comment_id = tx.last_insert_rowid();
        let comment = json!({"id": comment_id, "message": message, "added_at": added_at});
        tx.commit()?;
        Ok((
            std::fs::read(&temporary).map_err(|_| rusqlite::Error::InvalidQuery)?,
            comment,
        ))
    })();
    let _ = std::fs::remove_file(&temporary);
    let (bytes, comment) = created.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })?;
    let revision: Option<i64> = sqlx::query_scalar("UPDATE shared_workspace SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$3 RETURNING revision")
        .bind(bytes).bind(id).bind(input.expected_revision).fetch_optional(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save shared task comment".into()))?;
    let Some(revision) = revision else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; reload comments before retrying".into(),
        ));
    };
    Ok(Json(json!({"revision": revision, "comment": comment})))
}

/// Reads one shared task plus the workspace revision. Android uses this after
/// a 409 to merge non-overlapping field edits or present a real conflict.
pub(crate) async fn shared_workspace_task(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    workspace_role(&state.db, id, user.sub).await?;
    let row: Option<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT revision,snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let Some((revision, snapshot)) = row else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "workspace not found".into(),
        ));
    };
    let temp = std::env::temp_dir().join(format!(
        "taskitty-shared-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let result = (|| -> Result<Value, rusqlite::Error> {
        Ok(
            json!({"revision": revision, "task": shared_task_payload(&rusqlite::Connection::open(&temp)?, task_id)?}),
        )
    })();
    let _ = std::fs::remove_file(&temp);
    result.map(Json).map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })
}

/// Applies one shared Android task edit to the authoritative SQLite snapshot.
/// The PostgreSQL revision condition prevents a stale phone or desktop snapshot
/// from overwriting a newer change. Fields omitted from the patch are never
/// written, enabling a client-side three-way merge for disjoint field edits.
pub(crate) async fn edit_shared_workspace_task(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((id, task_id)): Path<(Uuid, i64)>,
    Json(input): Json<SharedTaskPatch>,
) -> ApiResult<Json<Value>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot edit shared tasks"));
    }
    if input.expected_revision < 1 {
        return Err(bad("expected_revision must be positive"));
    }
    if input
        .name
        .as_ref()
        .is_some_and(|name| name.trim().is_empty())
    {
        return Err(bad("task name cannot be empty"));
    }
    if input.name.is_none()
        && input.description.is_none()
        && input.done.is_none()
        && input.doing.is_none()
        && input.on_hold.is_none()
        && input.due.is_none()
    {
        return Err(bad("provide at least one task field"));
    }
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let snapshot =
        snapshot.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!(
        "taskitty-shared-edit-{id}-{task_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let update = (|| -> Result<(Vec<u8>, Value), rusqlite::Error> {
        let mut db = rusqlite::Connection::open(&temp)?;
        let tx = db.transaction()?;
        let changed = tx.execute("UPDATE card SET name=COALESCE(?1,name),description=COALESCE(?2,description),done=COALESCE(?3,done),doing=COALESCE(?4,doing),onhold=COALESCE(?5,onhold),due_datetime=COALESCE(?6,due_datetime) WHERE id=?7 AND deleted=0",
            rusqlite::params![input.name.as_deref().map(str::trim), input.description.as_deref(), input.done, input.doing, input.on_hold, input.due.as_deref(), task_id])?;
        if changed != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let task = shared_task_payload(&tx, task_id)?;
        tx.commit()?;
        Ok((
            std::fs::read(&temp).map_err(|_| rusqlite::Error::InvalidQuery)?,
            task,
        ))
    })();
    let _ = std::fs::remove_file(&temp);
    let (bytes, task) = update.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "task not found in shared workspace".into(),
        )
    })?;
    let revision: Option<i64> = sqlx::query_scalar("UPDATE shared_workspace SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$3 RETURNING revision")
        .bind(bytes).bind(id).bind(input.expected_revision).fetch_optional(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save shared task".into()))?;
    let Some(revision) = revision else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; the task was not saved. Pull and merge before retrying."
                .into(),
        ));
    };
    Ok(Json(json!({"revision": revision, "task": task})))
}

/// Creates a shared task in one existing list. Creation is intentionally
/// title-only in the Android flow; subsequent field-level edits use PATCH and
/// receive the same revision/merge protection as every other shared edit.
pub(crate) async fn create_shared_workspace_task(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<SharedTaskCreate>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    if workspace_role(&state.db, id, user.sub).await? == "viewer" {
        return Err(forbidden("viewers cannot create shared tasks"));
    }
    if input.expected_revision < 1 {
        return Err(bad("expected_revision must be positive"));
    }
    let name = input.name.trim();
    if name.is_empty() {
        return Err(bad("task name cannot be empty"));
    }
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load shared workspace".into(),
                )
            })?;
    let snapshot =
        snapshot.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))?;
    let temp = std::env::temp_dir().join(format!(
        "taskitty-shared-create-{id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temp, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open shared workspace".into(),
        )
    })?;
    let created = (|| -> Result<(Vec<u8>, Value), rusqlite::Error> {
        let mut db = rusqlite::Connection::open(&temp)?;
        let tx = db.transaction()?;
        tx.query_row(
            "SELECT id FROM list WHERE id=?1 AND deleted=0",
            [input.list_id],
            |r| r.get::<_, i64>(0),
        )?;
        let position: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position),-1)+1 FROM card WHERE list_id=?1",
            [input.list_id],
            |r| r.get(0),
        )?;
        let now = Utc::now().to_rfc3339();
        tx.execute("INSERT INTO card (list_id,position,name,added_datetime,edited_datetime,last_activity_datetime) VALUES (?1,?2,?3,?4,?4,?4)", rusqlite::params![input.list_id, position, name, now])?;
        let task_id = tx.last_insert_rowid();
        let task = shared_task_payload(&tx, task_id)?;
        tx.commit()?;
        Ok((
            std::fs::read(&temp).map_err(|_| rusqlite::Error::InvalidQuery)?,
            task,
        ))
    })();
    let _ = std::fs::remove_file(&temp);
    let (bytes, task) = created.map_err(|_| {
        ApiError(
            StatusCode::NOT_FOUND,
            "list not found in shared workspace".into(),
        )
    })?;
    let revision: Option<i64> = sqlx::query_scalar("UPDATE shared_workspace SET snapshot=$1,revision=revision+1,updated_at=now() WHERE id=$2 AND revision=$3 RETURNING revision")
        .bind(bytes).bind(id).bind(input.expected_revision).fetch_optional(&state.db).await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not save shared task".into()))?;
    let Some(revision) = revision else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "workspace revision changed; the task was not created. Pull before retrying.".into(),
        ));
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({"revision": revision, "task": task})),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_payload_lists_attachment_placeholders_without_bytes() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE board (id INTEGER PRIMARY KEY,name TEXT,description TEXT,deleted INTEGER);
             CREATE TABLE list (id INTEGER PRIMARY KEY,board_id INTEGER,position INTEGER,name TEXT,deleted INTEGER);
             CREATE TABLE card (id INTEGER PRIMARY KEY,list_id INTEGER,position INTEGER,name TEXT,description TEXT,done INTEGER,doing INTEGER,onhold INTEGER,due_datetime TEXT,coverAttachmentId INTEGER,deleted INTEGER);
             CREATE TABLE tag (id INTEGER PRIMARY KEY,board_id INTEGER,name TEXT,color TEXT,deleted INTEGER);
             CREATE TABLE card_tag (id INTEGER PRIMARY KEY,card_id INTEGER,tag_id INTEGER,deleted INTEGER);
             CREATE TABLE comment (id INTEGER PRIMARY KEY,card_id INTEGER);
             CREATE TABLE attachment (id INTEGER PRIMARY KEY,name TEXT,file BLOB,filePath TEXT,link TEXT);
             CREATE TABLE card_attachment (id INTEGER PRIMARY KEY,card_id INTEGER,attachment_id INTEGER);
             INSERT INTO board VALUES (1,'B','',0);
             INSERT INTO list VALUES (2,1,0,'L',0);
             INSERT INTO card VALUES (3,2,0,'T','',0,0,0,'',6,0);
             INSERT INTO attachment VALUES (5,'notes.pdf',X'25504446',NULL,NULL);
             INSERT INTO attachment VALUES (6,'cover.png',NULL,'taskitty-assets/abc',NULL);
             INSERT INTO attachment VALUES (7,'',X'89504E470D0A1A0A',NULL,NULL);
             INSERT INTO attachment VALUES (8,'site',NULL,NULL,'https://example.com');
             INSERT INTO card_attachment (card_id,attachment_id) VALUES (3,5),(3,6),(3,7),(3,8);",
        )
        .unwrap();
        let payload = shared_board_payload(&db, 1, false).unwrap();
        let task = &payload["lists"][0]["tasks"][0];
        assert!(task.get("images").is_none());
        let attachments = task["attachments"].as_array().unwrap();
        assert_eq!(
            attachments.len(),
            3,
            "URL-only attachments are not downloadable"
        );
        assert_eq!(attachments[0]["id"], 6);
        assert_eq!(attachments[0]["cover"], true);
        assert_eq!(attachments[0]["image"], true);
        assert!(attachments[0]["byte_len"].is_null());
        assert_eq!(attachments[1]["name"], "notes.pdf");
        assert_eq!(attachments[1]["byte_len"], 4);
        assert_eq!(attachments[1]["image"], false);
        assert_eq!(attachments[2]["name"], "Attachment 7");
        assert_eq!(attachments[2]["image"], true);
        assert!(!payload.to_string().contains("data_base64"));

        let public = shared_board_payload(&db, 1, true).unwrap();
        assert!(public["lists"][0]["tasks"][0].get("attachments").is_none());
        assert_eq!(
            public["lists"][0]["tasks"][0]["images"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}
