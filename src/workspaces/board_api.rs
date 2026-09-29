//! Authenticated, bounded board reads for browser clients.
//!
//! These endpoints deliberately differ from the compact Android board graph:
//! they carry a workspace revision, paginate card rows, and never serialize
//! attachment bytes as part of board loading.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult};
use crate::workspaces::workspace_role;

#[derive(Deserialize)]
pub(crate) struct TaskPageQuery {
    offset: Option<i64>,
    limit: Option<i64>,
}

const DEFAULT_PAGE_SIZE: i64 = 32;
const MAX_PAGE_SIZE: i64 = 100;

async fn authorized_snapshot(
    headers: &HeaderMap,
    state: &AppState,
    workspace_id: Uuid,
) -> ApiResult<(i64, Vec<u8>)> {
    let user = authenticated(headers, &state.jwt_secret)?;
    workspace_role(&state.db, workspace_id, user.sub).await?;
    sqlx::query_as::<_, (i64, Vec<u8>)>(
        "SELECT revision,snapshot FROM shared_workspace WHERE id=$1",
    )
    .bind(workspace_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not load workspace".into(),
        )
    })?
    .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "workspace not found".into()))
}

fn with_snapshot<T>(
    workspace_id: Uuid,
    snapshot: &[u8],
    read: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
) -> Result<T, rusqlite::Error> {
    let path = std::env::temp_dir().join(format!(
        "taskitty-board-read-{workspace_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&path, snapshot).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let result = Connection::open(&path).and_then(|db| read(&db));
    let _ = std::fs::remove_file(path);
    result
}

fn read_board_layout(db: &Connection, board_id: i64) -> Result<Value, rusqlite::Error> {
    let board = db.query_row(
        "SELECT id,COALESCE(name,'Untitled'),COALESCE(description,''),\
         COALESCE(hasBackgroundColor,0),backgroundColor,\
         COALESCE(moveCardOnMarkDone,0),COALESCE(moveCardOnMarkDoneToListId,0),\
         COALESCE(moveCardOnMarkDoing,0),COALESCE(moveCardOnMarkDoingToListId,0),\
         COALESCE(moveCardOnMarkOnHold,0),COALESCE(moveCardOnMarkOnHoldToListId,0),\
         COALESCE(autoAssignSuggestedTags,1),COALESCE(colorCardsByFirstTag,0) \
         FROM board WHERE id=?1 AND COALESCE(deleted,0)=0",
        [board_id],
        |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "name": row.get::<_, String>(1)?,
                "description": row.get::<_, String>(2)?,
                "has_background_color": row.get::<_, bool>(3)?,
                "background_color": row.get::<_, Option<String>>(4)?,
                "move_card_on_mark_done": row.get::<_, bool>(5)?,
                "move_card_on_mark_done_to_list_id": row.get::<_, i64>(6)?,
                "move_card_on_mark_doing": row.get::<_, bool>(7)?,
                "move_card_on_mark_doing_to_list_id": row.get::<_, i64>(8)?,
                "move_card_on_mark_on_hold": row.get::<_, bool>(9)?,
                "move_card_on_mark_on_hold_to_list_id": row.get::<_, i64>(10)?,
                "auto_assign_suggested_tags": row.get::<_, bool>(11)?,
                "color_cards_by_first_tag": row.get::<_, bool>(12)?,
            }))
        },
    )?;

    let mut list_statement = db.prepare(
        "SELECT l.id,l.board_id,l.position,COALESCE(l.name,'Untitled'),\
         COALESCE(l.hasColor,0),l.color,COALESCE(l.hidden,0),\
         (SELECT COUNT(*) FROM card c WHERE c.list_id=l.id AND COALESCE(c.deleted,0)=0) \
         FROM list l WHERE l.board_id=?1 AND COALESCE(l.deleted,0)=0 \
         ORDER BY l.position,l.rowid",
    )?;
    let lists = list_statement
        .query_map([board_id], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "board_id": row.get::<_, i64>(1)?,
                "position": row.get::<_, i64>(2)?,
                "name": row.get::<_, String>(3)?,
                "has_color": row.get::<_, bool>(4)?,
                "color": row.get::<_, Option<String>>(5)?,
                "hidden": row.get::<_, bool>(6)?,
                "task_total": row.get::<_, i64>(7)?,
                "tasks": Vec::<Value>::new(),
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut tag_statement = db.prepare(
        "SELECT id,board_id,COALESCE(name,''),color,\
         COALESCE(useEstimatedCompletionDuration,0),\
         minEstimatedCompletionTimeUnit,COALESCE(minEstimatedCompletionTime,0),\
         maxEstimatedCompletionTimeUnit,COALESCE(maxEstimatedCompletionTime,0) \
         FROM tag WHERE board_id=?1 AND COALESCE(deleted,0)=0 ORDER BY rowid",
    )?;
    let tags = tag_statement
        .query_map([board_id], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "board_id": row.get::<_, i64>(1)?,
                "name": row.get::<_, String>(2)?,
                "color": row.get::<_, Option<String>>(3)?,
                "has_color": row.get::<_, Option<String>>(3)?.is_some(),
                "use_estimated_completion_duration": row.get::<_, bool>(4)?,
                "min_estimated_completion_time_unit": row.get::<_, Option<String>>(5)?,
                "min_estimated_completion_time": row.get::<_, f64>(6)?,
                "max_estimated_completion_time_unit": row.get::<_, Option<String>>(7)?,
                "max_estimated_completion_time": row.get::<_, f64>(8)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut board = board;
    board["lists"] = json!(lists);
    board["tags"] = json!(tags);
    board["members"] = json!([]);
    Ok(board)
}

fn read_task_page(
    db: &Connection,
    list_id: i64,
    offset: i64,
    limit: i64,
) -> Result<Value, rusqlite::Error> {
    let list = db.query_row(
        "SELECT id,board_id,position,COALESCE(name,'Untitled'),COALESCE(hasColor,0),color,\
         COALESCE(hidden,0),(SELECT COUNT(*) FROM card c WHERE c.list_id=list.id AND COALESCE(c.deleted,0)=0) \
         FROM list WHERE id=?1 AND COALESCE(deleted,0)=0",
        [list_id],
        |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "board_id": row.get::<_, i64>(1)?,
                "position": row.get::<_, i64>(2)?,
                "name": row.get::<_, String>(3)?,
                "has_color": row.get::<_, bool>(4)?,
                "color": row.get::<_, Option<String>>(5)?,
                "hidden": row.get::<_, bool>(6)?,
                "task_total": row.get::<_, i64>(7)?,
            }))
        },
    )?;
    let total = list["task_total"].as_i64().unwrap_or_default();
    let mut statement = db.prepare(
        "SELECT c.id,c.list_id,c.position,COALESCE(c.name,'Untitled'),COALESCE(c.description,''),\
         COALESCE(c.hasColor,0),c.color,COALESCE(c.hidden,0),COALESCE(c.done,0),\
         COALESCE(c.released,0),COALESCE(c.doing,0),COALESCE(c.onhold,0),\
         COALESCE(c.added_datetime,''),COALESCE(c.edited_datetime,''),\
         COALESCE(c.repeat,0),COALESCE(c.repeat_interval,0),c.repeat_unit,\
         COALESCE(c.hasStartDate,0),c.start_datetime,COALESCE(c.hasDueDate,0),\
         c.due_datetime,c.done_datetime,c.released_datetime,c.coverAttachmentId \
         FROM card c WHERE c.list_id=?1 AND COALESCE(c.deleted,0)=0 \
         ORDER BY c.position,c.rowid LIMIT ?2 OFFSET ?3",
    )?;
    let tasks = statement
        .query_map(rusqlite::params![list_id, limit, offset], |row| {
            let task_id: i64 = row.get(0)?;
            let mut tag_statement = db.prepare(
                "SELECT t.id,t.board_id,COALESCE(t.name,''),t.color,\
                 COALESCE(t.useEstimatedCompletionDuration,0),\
                 t.minEstimatedCompletionTimeUnit,COALESCE(t.minEstimatedCompletionTime,0),\
                 t.maxEstimatedCompletionTimeUnit,COALESCE(t.maxEstimatedCompletionTime,0) \
                 FROM tag t JOIN card_tag ct ON ct.tag_id=t.id \
                 WHERE ct.card_id=?1 AND COALESCE(ct.deleted,0)=0 AND COALESCE(t.deleted,0)=0 \
                 ORDER BY ct.rowid",
            )?;
            let tags = tag_statement
                .query_map([task_id], |tag| {
                    Ok(json!({
                        "id": tag.get::<_, i64>(0)?,
                        "board_id": tag.get::<_, i64>(1)?,
                        "name": tag.get::<_, String>(2)?,
                        "color": tag.get::<_, Option<String>>(3)?,
                        "has_color": tag.get::<_, Option<String>>(3)?.is_some(),
                        "use_estimated_completion_duration": tag.get::<_, bool>(4)?,
                        "min_estimated_completion_time_unit": tag.get::<_, Option<String>>(5)?,
                        "min_estimated_completion_time": tag.get::<_, f64>(6)?,
                        "max_estimated_completion_time_unit": tag.get::<_, Option<String>>(7)?,
                        "max_estimated_completion_time": tag.get::<_, f64>(8)?,
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let comment_count: i64 = db.query_row(
                "SELECT COUNT(*) FROM comment WHERE card_id=?1",
                [task_id],
                |comment| comment.get(0),
            )?;
            Ok(json!({
                "id": task_id,
                "list_id": row.get::<_, i64>(1)?,
                "position": row.get::<_, i64>(2)?,
                "name": row.get::<_, String>(3)?,
                "description": row.get::<_, String>(4)?,
                "has_color": row.get::<_, bool>(5)?,
                "color": row.get::<_, Option<String>>(6)?,
                "hidden": row.get::<_, bool>(7)?,
                "done": row.get::<_, bool>(8)?,
                "released": row.get::<_, bool>(9)?,
                "doing": row.get::<_, bool>(10)?,
                "on_hold": row.get::<_, bool>(11)?,
                "added_datetime": row.get::<_, String>(12)?,
                "edited_datetime": row.get::<_, String>(13)?,
                "repeat": row.get::<_, bool>(14)?,
                "repeat_interval": row.get::<_, i64>(15)?,
                "repeat_unit": row.get::<_, Option<String>>(16)?,
                "has_start_date": row.get::<_, bool>(17)?,
                "start_datetime": row.get::<_, Option<String>>(18)?,
                "has_due_date": row.get::<_, bool>(19)?,
                "due_datetime": row.get::<_, Option<String>>(20)?,
                "due": row.get::<_, Option<String>>(20)?.unwrap_or_default(),
                "done_datetime": row.get::<_, Option<String>>(21)?,
                "released_datetime": row.get::<_, Option<String>>(22)?,
                "cover_attachment_id": row.get::<_, Option<i64>>(23)?,
                "comment_count": comment_count,
                "tags": tags,
                "checklists": [],
                "comments": [],
                "milestones": [],
                "members": [],
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut list = list;
    list["tasks"] = json!(tasks);
    Ok(json!({ "list": list, "offset": offset, "limit": limit, "total": total }))
}

pub(crate) async fn shared_board_layout(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((workspace_id, board_id)): Path<(Uuid, i64)>,
) -> ApiResult<Json<Value>> {
    let (revision, snapshot) = authorized_snapshot(&headers, &state, workspace_id).await?;
    let board = with_snapshot(workspace_id, &snapshot, |db| {
        read_board_layout(db, board_id)
    })
    .map_err(|error| {
        if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
            ApiError(
                StatusCode::NOT_FOUND,
                "board not found in shared workspace".into(),
            )
        } else {
            tracing::error!(%workspace_id, board_id, %error, "could not read shared board layout");
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read board layout".into(),
            )
        }
    })?;
    Ok(Json(json!({ "revision": revision, "board": board })))
}

pub(crate) async fn shared_list_task_page(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path((workspace_id, list_id)): Path<(Uuid, i64)>,
    Query(query): Query<TaskPageQuery>,
) -> ApiResult<Json<Value>> {
    let offset = query.offset.unwrap_or(0);
    if offset < 0 {
        return Err(super::bad("offset must be zero or greater"));
    }
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE);
    if limit < 1 {
        return Err(super::bad("limit must be at least 1"));
    }
    let limit = limit.min(MAX_PAGE_SIZE);
    let (revision, snapshot) = authorized_snapshot(&headers, &state, workspace_id).await?;
    let page = with_snapshot(workspace_id, &snapshot, |db| {
        read_task_page(db, list_id, offset, limit)
    })
    .map_err(|error| {
        if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
            ApiError(
                StatusCode::NOT_FOUND,
                "list not found in shared workspace".into(),
            )
        } else {
            tracing::error!(%workspace_id, list_id, %error, "could not read shared task page");
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read task page".into(),
            )
        }
    })?;
    Ok(Json(json!({ "revision": revision, "page": page })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task_page_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE list (id INTEGER PRIMARY KEY,board_id INTEGER,position INTEGER,name TEXT,hasColor INTEGER,color TEXT,hidden INTEGER,deleted INTEGER);
             CREATE TABLE card (id INTEGER PRIMARY KEY,list_id INTEGER,position INTEGER,name TEXT,description TEXT,hasColor INTEGER,color TEXT,hidden INTEGER,done INTEGER,released INTEGER,doing INTEGER,onhold INTEGER,added_datetime TEXT,edited_datetime TEXT,repeat INTEGER,repeat_interval INTEGER,repeat_unit TEXT,hasStartDate INTEGER,start_datetime TEXT,hasDueDate INTEGER,due_datetime TEXT,done_datetime TEXT,released_datetime TEXT,coverAttachmentId INTEGER,deleted INTEGER);
             CREATE TABLE tag (id INTEGER PRIMARY KEY,board_id INTEGER,name TEXT,color TEXT,useEstimatedCompletionDuration INTEGER,minEstimatedCompletionTimeUnit TEXT,minEstimatedCompletionTime REAL,maxEstimatedCompletionTimeUnit TEXT,maxEstimatedCompletionTime REAL,deleted INTEGER);
             CREATE TABLE card_tag (id INTEGER PRIMARY KEY,card_id INTEGER,tag_id INTEGER,deleted INTEGER);
             CREATE TABLE comment (id INTEGER PRIMARY KEY,card_id INTEGER);
             INSERT INTO list VALUES (4,2,0,'Doing',0,NULL,0,0);
             INSERT INTO card VALUES (10,4,0,'First','details',0,NULL,0,0,0,1,0,'','',0,0,NULL,0,NULL,1,'2026-10-02',NULL,NULL,80,0);
             INSERT INTO card VALUES (11,4,1,'Second','',0,NULL,0,0,0,0,0,'','',0,0,NULL,0,NULL,0,NULL,NULL,NULL,NULL,0);
             INSERT INTO tag VALUES (3,2,'Browser','#445566',0,NULL,0,NULL,0,0);
             INSERT INTO card_tag VALUES (1,10,3,0);
             INSERT INTO comment VALUES (1,10),(2,10);",
        )
        .unwrap();
        db
    }

    #[test]
    fn task_pages_are_bounded_revision_ready_and_do_not_embed_attachments() {
        let db = task_page_db();
        let page = read_task_page(&db, 4, 1, 1).unwrap();
        assert_eq!(page["list"]["task_total"], 2);
        assert_eq!(page["list"]["tasks"].as_array().unwrap().len(), 1);
        let task = &page["list"]["tasks"][0];
        assert_eq!(task["id"], 11);
        assert!(task.get("attachments").is_none());
        assert!(task.get("images").is_none());
    }

    #[test]
    fn task_page_includes_task_metadata_without_attachment_payloads() {
        let db = task_page_db();
        let page = read_task_page(&db, 4, 0, 32).unwrap();
        let task = &page["list"]["tasks"][0];
        assert_eq!(task["due_datetime"], "2026-10-02");
        assert_eq!(task["comment_count"], 2);
        assert_eq!(task["tags"][0]["name"], "Browser");
        assert_eq!(task["cover_attachment_id"], 80);
        assert!(task.get("images").is_none());
    }

    #[test]
    fn board_layout_includes_counts_and_metadata_but_no_task_rows() {
        let db = task_page_db();
        db.execute_batch(
            "CREATE TABLE board (id INTEGER PRIMARY KEY,name TEXT,description TEXT,hasBackgroundColor INTEGER,backgroundColor TEXT,moveCardOnMarkDone INTEGER,moveCardOnMarkDoneToListId INTEGER,moveCardOnMarkDoing INTEGER,moveCardOnMarkDoingToListId INTEGER,moveCardOnMarkOnHold INTEGER,moveCardOnMarkOnHoldToListId INTEGER,autoAssignSuggestedTags INTEGER,colorCardsByFirstTag INTEGER,deleted INTEGER);
             INSERT INTO board VALUES (2,'Release','Plan the release',0,NULL,0,0,0,0,0,0,1,0,0);",
        )
        .unwrap();
        let board = read_board_layout(&db, 2).unwrap();
        assert_eq!(board["name"], "Release");
        assert_eq!(board["lists"][0]["task_total"], 2);
        assert!(board["lists"][0]["tasks"].as_array().unwrap().is_empty());
        assert_eq!(board["tags"][0]["name"], "Browser");
    }
}
