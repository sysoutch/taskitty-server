//! Serves the browser client at `/`. Public board links (`/?board=<id>`) are
//! rewritten with that board's Open Graph and Twitter metadata so link
//! previews in chat apps describe the shared board instead of the generic app;
//! preview crawlers never run the SPA, so the values must exist in the served
//! HTML. Unknown or unpublished ids keep the default page, which also means a
//! crawler cannot probe for private boards through this route.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::Html,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::web;

#[derive(Deserialize)]
pub(crate) struct IndexQuery {
    board: Option<String>,
}

pub(crate) async fn index_page(
    Query(query): Query<IndexQuery>,
    State(state): State<AppState>,
) -> ApiResult<Html<String>> {
    let html =
        std::fs::read_to_string(format!("{}/index.html", web::CLIENT_ROOT)).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load client page".into(),
            )
        })?;
    let Some(public_id) = query
        .board
        .as_deref()
        .and_then(|raw| Uuid::parse_str(raw.trim()).ok())
    else {
        return Ok(Html(html));
    };
    let published: Option<(String, Uuid, i64)> = sqlx::query_as(
        "SELECT w.name,p.workspace_id,p.board_id FROM shared_public_board p JOIN shared_workspace w ON w.id=p.workspace_id WHERE p.public_id=$1",
    )
    .bind(public_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "could not load public board".into())
    })?;
    let Some((workspace_name, workspace_id, board_id)) = published else {
        return Ok(Html(html));
    };
    // The board's own name and description live in the workspace snapshot
    // (SQLite), mirroring how /v1/public/boards/{id} reads them.
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT snapshot FROM shared_workspace WHERE id=$1")
            .bind(workspace_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not load public workspace".into(),
                )
            })?;
    let Some(snapshot) = snapshot else {
        return Ok(Html(html));
    };
    let temporary =
        std::env::temp_dir().join(format!("taskitty-og-{public_id}-{}.sqlite", Uuid::new_v4()));
    if std::fs::write(&temporary, &snapshot).is_err() {
        return Ok(Html(html));
    }
    let board_meta: Option<(String, String)> = (|| {
        let sqlite = rusqlite::Connection::open(&temporary)?;
        sqlite.query_row(
            "SELECT COALESCE(name,'Untitled'),COALESCE(description,'') FROM board WHERE id=?1 AND COALESCE(deleted,0)=0",
            [board_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
    })()
    .ok();
    let _ = std::fs::remove_file(&temporary);
    let Some((board_name, board_description)) = board_meta else {
        return Ok(Html(html));
    };
    let workspace_name = workspace_name.trim().to_string();
    let title = if workspace_name.is_empty() {
        board_name.clone()
    } else {
        format!("{board_name} · {workspace_name}")
    };
    let description = if board_description.trim().is_empty() {
        if workspace_name.is_empty() {
            "A public Taskitty board.".to_string()
        } else {
            format!("Public Taskitty board in {workspace_name}.")
        }
    } else {
        board_description.trim().to_string()
    };
    let mut page = html;
    page = replace_title(&page, &title);
    page = replace_meta_content(&page, "property", "og:title", &title);
    page = replace_meta_content(&page, "property", "og:description", &description);
    page = replace_meta_content(&page, "name", "twitter:title", &title);
    page = replace_meta_content(&page, "name", "twitter:description", &description);
    Ok(Html(page))
}

/// Escapes a value for safe embedding in an HTML attribute or element body.
fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Replaces the `content` attribute of one `<meta>` tag identified by its
/// `property`/`name` key. Missing tags are tolerated so a stale client build
/// cannot break link previews for new boards.
fn replace_meta_content(html: &str, attr: &str, key: &str, value: &str) -> String {
    let marker = format!("{attr}=\"{key}\"");
    let Some(marker_at) = html.find(&marker) else {
        return html.to_string();
    };
    let after_marker = marker_at + marker.len();
    let Some(content_rel) = html[after_marker..].find("content=\"") else {
        return html.to_string();
    };
    let content_start = after_marker + content_rel + "content=\"".len();
    let Some(close_rel) = html[content_start..].find('"') else {
        return html.to_string();
    };
    let close = content_start + close_rel;
    let mut page = String::with_capacity(html.len());
    page.push_str(&html[..content_start]);
    page.push_str(&escape_html(value));
    page.push_str(&html[close..]);
    page
}

/// Replaces the text between `<title>` and `</title>`, if present.
fn replace_title(html: &str, title: &str) -> String {
    let Some(open_at) = html.find("<title>") else {
        return html.to_string();
    };
    let open_end = open_at + "<title>".len();
    let Some(close_rel) = html[open_end..].find("</title>") else {
        return html.to_string();
    };
    let close = open_end + close_rel;
    let mut page = String::with_capacity(html.len());
    page.push_str(&html[..open_end]);
    page.push_str(&escape_html(title));
    page.push_str(&html[close..]);
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_board_meta_rewrites_title_and_social_tags() {
        let html = "<title>Taskitty — Projects, organized</title>\n<meta property=\"og:title\" content=\"Taskitty — Projects, organized\">\n<meta property=\"og:description\" content=\"A friendly workspace.\">\n<meta name=\"twitter:title\" content=\"Taskitty — Projects, organized\">\n<meta name=\"twitter:description\" content=\"A friendly workspace.\">";
        let page = replace_title(html, "Release Plan · Demo Workspace");
        let page = replace_meta_content(
            &page,
            "property",
            "og:title",
            "Release Plan · Demo Workspace",
        );
        let page = replace_meta_content(
            &page,
            "property",
            "og:description",
            "Ship the \"big\" release & more",
        );
        let page = replace_meta_content(
            &page,
            "name",
            "twitter:title",
            "Release Plan · Demo Workspace",
        );
        let page = replace_meta_content(
            &page,
            "name",
            "twitter:description",
            "Ship the \"big\" release & more",
        );
        assert!(page.contains("<title>Release Plan · Demo Workspace</title>"));
        assert!(page.contains("property=\"og:title\" content=\"Release Plan · Demo Workspace\""));
        assert!(page.contains(
            "property=\"og:description\" content=\"Ship the &quot;big&quot; release &amp; more\""
        ));
        assert!(page.contains("name=\"twitter:title\" content=\"Release Plan · Demo Workspace\""));
        assert!(page.contains(
            "name=\"twitter:description\" content=\"Ship the &quot;big&quot; release &amp; more\""
        ));
    }

    #[test]
    fn public_board_meta_leaves_missing_tags_untouched() {
        let html = "<title>Taskitty</title><meta property=\"og:type\" content=\"website\">";
        assert_eq!(
            replace_title(html, "Board"),
            "<title>Board</title><meta property=\"og:type\" content=\"website\">"
        );
        assert_eq!(
            replace_meta_content(html, "property", "og:title", "Board"),
            html
        );
    }

    #[test]
    fn public_board_meta_escapes_attribute_breakouts() {
        let html = "<meta property=\"og:title\" content=\"default\">";
        let page = replace_meta_content(
            html,
            "property",
            "og:title",
            "x\"><script>alert(1)</script>",
        );
        assert!(page.contains("content=\"x&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\""));
        assert!(!page.contains("<script>"));
    }
}
