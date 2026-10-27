//! Public board publishing. Workspace owners mark individual boards as public;
//! the anonymous endpoints below power shared links and their chat-app link
//! previews (see `index_page`).

pub mod index_page;

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::auth::authenticated;
use crate::error::{ApiError, ApiResult, bad};
use crate::workspaces::shared::shared_board_payload;

#[derive(Clone, Serialize, sqlx::FromRow)]
pub(crate) struct PublicBoard {
    public_id: Uuid,
    workspace_id: Uuid,
    board_id: i64,
    public_label: String,
    hidden_list_ids: Value,
    show_descriptions: bool,
    show_tags: bool,
    show_images: bool,
    show_due_dates: bool,
}

#[derive(Serialize)]
pub(crate) struct PublicBoardSummary {
    public_id: Uuid,
    name: String,
    workspace_name: String,
}

#[derive(Deserialize)]
pub(crate) struct PublicBoardUpdate {
    board_id: i64,
    published: bool,
    #[serde(default)]
    public_label: String,
    #[serde(default)]
    hidden_list_ids: Vec<i64>,
    #[serde(default = "default_true")]
    show_descriptions: bool,
    #[serde(default = "default_true")]
    show_tags: bool,
    #[serde(default)]
    show_images: bool,
    #[serde(default = "default_true")]
    show_due_dates: bool,
}

fn default_true() -> bool {
    true
}

/// Lists the owner's public-board settings for one workspace. The board name is
/// read from the SQLite snapshot so the UI can show what each link shares.
pub(crate) async fn list_public_board_settings(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<Value>>> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    crate::workspaces::workspace_role(&state.db, id, user.sub).await?;
    let rows: Vec<(Uuid, i64, String, Value, bool, bool, bool, bool)> = sqlx::query_as(
        "SELECT public_id,board_id,public_label,hidden_list_ids,show_descriptions,show_tags,show_images,show_due_dates FROM shared_public_board WHERE workspace_id=$1 ORDER BY board_id",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not load public board settings".into(),
        )
    })?;
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load workspace".into(),
            )
        })?;
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-public-settings-{id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not read workspace boards".into(),
        )
    })?;
    let mut settings = Vec::with_capacity(rows.len());
    for (
        public_id,
        board_id,
        public_label,
        hidden_list_ids,
        show_descriptions,
        show_tags,
        show_images,
        show_due_dates,
    ) in rows
    {
        let name: Option<String> = (|| {
            let sqlite = rusqlite::Connection::open(&temporary)?;
            sqlite.query_row(
                "SELECT COALESCE(name,'Untitled') FROM board WHERE id=?1 AND COALESCE(deleted,0)=0",
                [board_id],
                |row| row.get(0),
            )
        })()
        .ok();
        settings.push(json!({
            "public_id": public_id,
            "board_id": board_id,
            "name": name.unwrap_or_else(|| "Untitled".into()),
            "published": true,
            "public_label": public_label,
            "hidden_list_ids": hidden_list_ids,
            "show_descriptions": show_descriptions,
            "show_tags": show_tags,
            "show_images": show_images,
            "show_due_dates": show_due_dates,
        }));
    }
    let _ = std::fs::remove_file(&temporary);
    Ok(Json(settings))
}

fn validate_public_board_settings(input: &PublicBoardUpdate) -> ApiResult<()> {
    if input.board_id < 1 {
        return Err(bad("board_id must be positive"));
    }
    let label = input.public_label.trim();
    if label.len() > 80 {
        return Err(bad("public_label must be at most 80 characters"));
    }
    for list_id in &input.hidden_list_ids {
        if *list_id < 1 {
            return Err(bad("hidden_list_ids entries must be positive"));
        }
    }
    Ok(())
}

/// Creates, updates or unpublishes one public board. Unpublishing is a hard
/// delete: the random UUID link stops resolving immediately and cannot be
/// guessed back into existence.
pub(crate) async fn save_public_board_settings(
    headers: HeaderMap,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(input): Json<PublicBoardUpdate>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = authenticated(&headers, &state.jwt_secret)?;
    crate::workspaces::require_workspace_owner(&state.db, id, user.sub).await?;
    validate_public_board_settings(&input)?;
    if !input.published {
        let result =
            sqlx::query("DELETE FROM shared_public_board WHERE workspace_id=$1 AND board_id=$2")
                .bind(id)
                .bind(input.board_id)
                .execute(&state.db)
                .await
                .map_err(|_| {
                    ApiError(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "could not unpublish board".into(),
                    )
                })?;
        if result.rows_affected() == 0 {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "public board not found".into(),
            ));
        }
        return Ok((StatusCode::NO_CONTENT, Json(json!({}))));
    }
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT public_id FROM shared_public_board WHERE workspace_id=$1 AND board_id=$2",
    )
    .bind(id)
    .bind(input.board_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not load public board".into(),
        )
    })?;
    let label = input.public_label.trim().to_string();
    let hidden: Value = serde_json::to_value(&input.hidden_list_ids).unwrap_or(Value::Null);
    let public_id = match row {
        Some((public_id,)) => {
            sqlx::query(
                "UPDATE shared_public_board SET public_label=$1,hidden_list_ids=$2,show_descriptions=$3,show_tags=$4,show_images=$5,show_due_dates=$6 WHERE workspace_id=$7 AND board_id=$8",
            )
            .bind(&label)
            .bind(hidden)
            .bind(input.show_descriptions)
            .bind(input.show_tags)
            .bind(input.show_images)
            .bind(input.show_due_dates)
            .bind(id)
            .bind(input.board_id)
            .execute(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not update public board".into(),
                )
            })?;
            public_id
        }
        None => {
            let created = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO shared_public_board (public_id,workspace_id,board_id,public_label,hidden_list_ids,show_descriptions,show_tags,show_images,show_due_dates) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            )
            .bind(created)
            .bind(id)
            .bind(input.board_id)
            .bind(&label)
            .bind(hidden)
            .bind(input.show_descriptions)
            .bind(input.show_tags)
            .bind(input.show_images)
            .bind(input.show_due_dates)
            .execute(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not publish board".into(),
                )
            })?;
            created
        }
    };
    Ok((StatusCode::CREATED, Json(json!({ "public_id": public_id }))))
}

/// Removes fields the owner hid from a shared-board graph before it leaves the
/// service. Hidden lists disappear entirely so their ids are not enumerable,
/// and internal identifiers (board/list/task ids, comment counts) are stripped
/// so anonymous readers cannot correlate or address rows directly.
fn redact_public_board_graph(mut graph: Value, board: &PublicBoard) -> Value {
    let hidden: HashSet<i64> =
        serde_json::from_value(board.hidden_list_ids.clone()).unwrap_or_default();
    if let Some(lists) = graph.get_mut("lists").and_then(Value::as_array_mut) {
        lists.retain(|list| {
            !list
                .get("id")
                .and_then(Value::as_i64)
                .is_some_and(|id| hidden.contains(&id))
        });
        for list in lists {
            if let Some(list) = list.as_object_mut() {
                list.remove("id");
            }
            if let Some(tasks) = list.get_mut("tasks").and_then(Value::as_array_mut) {
                for task in tasks {
                    if let Some(task) = task.as_object_mut() {
                        task.remove("id");
                        task.remove("comment_count");
                        if !board.show_descriptions {
                            task.remove("description");
                        }
                        if !board.show_tags {
                            task.remove("tags");
                        }
                        if !board.show_images {
                            task.remove("images");
                        }
                        if !board.show_due_dates {
                            task.remove("due");
                        }
                    }
                }
            }
        }
    }
    if let Some(graph) = graph.as_object_mut() {
        graph.remove("id");
    }
    graph
}

/// Anonymous read of one published board. The snapshot is copied to a
/// temporary SQLite file so the shared graph can be built with the same code
/// path as authenticated reads; nothing here accepts credentials.
pub(crate) async fn public_board(
    State(state): State<AppState>,
    Path(public_id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let board: PublicBoard = sqlx::query_as("SELECT public_id,workspace_id,board_id,public_label,hidden_list_ids,show_descriptions,show_tags,show_images,show_due_dates FROM shared_public_board WHERE public_id=$1")
        .bind(public_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load public board".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "public board not found".into()))?;
    let snapshot: Vec<u8> = sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
        .bind(board.workspace_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load public workspace".into(),
            )
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "public workspace not found".into()))?;
    let temporary = std::env::temp_dir().join(format!(
        "taskitty-public-{public_id}-{}.sqlite",
        Uuid::new_v4()
    ));
    std::fs::write(&temporary, snapshot).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not open public board".into(),
        )
    })?;
    let result = (|| -> Result<Value, rusqlite::Error> {
        shared_board_payload(&rusqlite::Connection::open(&temporary)?, board.board_id, true)
    })();
    let _ = std::fs::remove_file(&temporary);
    let graph = result.map_err(|error| match error {
        rusqlite::Error::QueryReturnedNoRows => {
            ApiError(StatusCode::NOT_FOUND, "public board not found".into())
        }
        _ => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "public board snapshot could not be read".into(),
        ),
    })?;
    Ok(Json(redact_public_board_graph(graph, &board)))
}

/// Anonymous directory of every published board. Only names and the random
/// public ids are exposed; workspace membership is never revealed. The display
/// name falls back to the workspace name when the owner left no label.
pub(crate) async fn list_public_boards(
    State(state): State<AppState>,
) -> ApiResult<Json<Vec<PublicBoardSummary>>> {
    let boards = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT p.public_id,CASE WHEN p.public_label='' THEN w.name ELSE p.public_label END,w.name \
         FROM shared_public_board p JOIN shared_workspace w ON w.id=p.workspace_id ORDER BY p.created_at DESC",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not list public boards".into(),
        )
    })?;
    Ok(Json(
        boards
            .into_iter()
            .map(|(public_id, name, workspace_name)| PublicBoardSummary {
                public_id,
                name,
                workspace_name,
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_graph_removes_hidden_lists_and_disabled_fields() {
        let board = PublicBoard {
            public_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            board_id: 1,
            public_label: String::new(),
            hidden_list_ids: json!([2]),
            show_descriptions: false,
            show_tags: false,
            show_images: false,
            show_due_dates: false,
        };
        let graph = json!({
            "id": 1,
            "lists": [
                {"id": 2, "name": "Private", "tasks": []},
                {"id": 3, "name": "Public", "tasks": [{
                    "id": 4, "name": "Ship", "description": "secret", "tags": ["internal"],
                    "images": ["image"], "due": "tomorrow", "comment_count": 3
                }]}
            ]
        });
        let graph = redact_public_board_graph(graph, &board);
        assert!(graph.get("id").is_none());
        assert_eq!(graph["lists"].as_array().unwrap().len(), 1);
        let task = &graph["lists"][0]["tasks"][0];
        assert!(task.get("id").is_none());
        assert!(task.get("description").is_none());
        assert!(task.get("tags").is_none());
        assert!(task.get("images").is_none());
        assert!(task.get("due").is_none());
        assert!(task.get("comment_count").is_none());
    }
}
