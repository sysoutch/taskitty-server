//! Static browser client location in the service container, plus the
//! search-engine indexing policy applied to everything the service serves.

use axum::{
    extract::Request,
    http::{HeaderValue, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

pub const CLIENT_ROOT: &str = "/usr/local/share/global-data-service/web";

/// Sent on every response while indexing is disabled. The header also covers
/// API JSON, attachments, and public-board pages, which `robots.txt` alone
/// cannot keep out of an index once a crawler finds a link to them.
pub const NO_INDEX: &str = "noindex, nofollow";

/// `/robots.txt` body for the configured policy (`ALLOW_SEARCH_INDEXING`).
pub fn robots_txt(indexing_allowed: bool) -> &'static str {
    if indexing_allowed {
        "User-agent: *\nAllow: /\n"
    } else {
        "User-agent: *\nDisallow: /\n"
    }
}

pub async fn robots_response(indexing_allowed: bool) -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        robots_txt(indexing_allowed),
    )
        .into_response()
}

/// Adds `X-Robots-Tag: noindex, nofollow` unless a handler already set one.
pub async fn no_index_middleware(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .entry("x-robots-tag")
        .or_insert(HeaderValue::from_static(NO_INDEX));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robots_txt_disallows_everything_by_default() {
        assert_eq!(robots_txt(false), "User-agent: *\nDisallow: /\n");
        assert_eq!(robots_txt(true), "User-agent: *\nAllow: /\n");
    }
}
