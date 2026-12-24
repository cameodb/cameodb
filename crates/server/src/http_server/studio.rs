//! CameoDB Studio, the browser workbench, served by the node it shows (ROADMAP Z5).
//!
//! The files are compiled in from `crates/server/studio`, so a node carries its Studio with it and
//! the two cannot be of different versions. They are public: they are the same on every node and
//! say nothing about this one. What the page shows it asks of the ordinary API, from the browser,
//! with the key its user pastes, and is refused what that key is refused.

use std::sync::LazyLock;

use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use xxhash_rust::xxh3::xxh3_64;

use crate::http_server::routes::fallback_handler;

struct File {
    name: &'static str,
    content_type: &'static str,
    body: &'static [u8],
}

const INDEX: &str = "index.html";

const FILES: &[File] = &[
    File {
        name: INDEX,
        content_type: "text/html; charset=utf-8",
        body: include_bytes!("../../studio/index.html"),
    },
    File {
        name: "studio.js",
        content_type: "text/javascript; charset=utf-8",
        body: include_bytes!("../../studio/studio.js"),
    },
    File {
        name: "agents.js",
        content_type: "text/javascript; charset=utf-8",
        body: include_bytes!("../../studio/agents.js"),
    },
    File {
        name: "studio.css",
        content_type: "text/css; charset=utf-8",
        body: include_bytes!("../../studio/studio.css"),
    },
    File {
        name: "favicon.svg",
        content_type: "image/svg+xml",
        body: include_bytes!("../../studio/favicon.svg"),
    },
    File {
        name: "favicon.ico",
        content_type: "image/x-icon",
        body: include_bytes!("../../studio/favicon.ico"),
    },
];

/// Scripts, styles and requests from this node alone, nothing inline, and no frame around it: a
/// document's text that got past the page's escaping would still find nothing to run it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                      connect-src 'self'; form-action 'none'; frame-ancestors 'none'; \
                      base-uri 'none'";

/// Each file's tag, from its content: a new build's files are fetched, the same ones are not.
/// Weak, since the response may be compressed on its way out.
static TAGS: LazyLock<Vec<HeaderValue>> = LazyLock::new(|| {
    FILES
        .iter()
        .map(|file| {
            HeaderValue::from_str(&format!("W/\"{:016x}\"", xxh3_64(file.body)))
                .expect("hex in quotes is a header value")
        })
        .collect()
});

/// `/` and `/studio`: to the page. A relative address, so it holds behind a proxy that serves the
/// node under a path of its own.
pub(super) async fn to_studio_handler() -> Response {
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, "studio/")],
    )
        .into_response()
}

pub(super) async fn studio_page_handler(headers: HeaderMap) -> Response {
    serve(INDEX, &headers).expect("the page is one of the files")
}

pub(super) async fn studio_file_handler(
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    match serve(&name, &headers) {
        Some(response) => response,
        None => fallback_handler(uri).await.into_response(),
    }
}

fn serve(name: &str, request: &HeaderMap) -> Option<Response> {
    let at = FILES.iter().position(|file| file.name == name)?;
    let (file, tag) = (&FILES[at], &TAGS[at]);
    let known = request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim().as_bytes() == tag.as_bytes());

    let mut response = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, file.content_type)], file.body).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::ETAG, tag.clone());
    for (name, value) in [
        // Kept, and asked about each time: an upgraded node is never shown by its old page.
        (header::CACHE_CONTROL, "no-cache"),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(name: &str) -> &'static str {
        let file = FILES.iter().find(|file| file.name == name).expect(name);
        std::str::from_utf8(file.body).expect("utf-8")
    }

    /// The policy refuses an inline script, handler or style without an error anyone would see: the
    /// page would only look or act wrong. So there is none in the page, nor in what the script writes.
    #[test]
    fn nothing_in_the_page_needs_what_the_policy_refuses() {
        for name in [INDEX, "studio.js", "agents.js"] {
            let text = text(name);
            for inline in [
                " style=\"",
                "<style",
                "javascript:",
                " onclick=",
                " onload=",
            ] {
                assert!(!text.contains(inline), "{name} holds {inline:?}");
            }
        }
        assert_eq!(text(INDEX).matches("<script").count(), 2);
        assert_eq!(text(INDEX).matches("<script src=\"").count(), 2);
        for gone in ["eval(", "new Function"] {
            assert!(!text("studio.js").contains(gone) && !text("agents.js").contains(gone));
        }
    }

    /// Everything the page loads is one of the files served beside it.
    #[test]
    fn every_file_the_page_names_is_served() {
        let page = text(INDEX);
        let named = ["src=\"", "href=\""]
            .iter()
            .flat_map(|attr| page.split(attr).skip(1))
            .map(|rest| rest.split('"').next().expect("a closing quote"))
            .filter(|target| !target.starts_with('#'));
        let mut seen = 0;
        for target in named {
            assert!(FILES.iter().any(|file| file.name == target), "{target}");
            seen += 1;
        }
        assert!(seen >= 5, "read {seen} of the page's files");
    }

    #[test]
    fn a_file_the_browser_has_is_not_sent_again() {
        let fresh = serve("studio.js", &HeaderMap::new()).expect("served");
        assert_eq!(fresh.status(), StatusCode::OK);
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, fresh.headers()[header::ETAG].clone());
        let again = serve("studio.js", &headers).expect("served");
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            serve("studio.css", &headers).expect("served").status(),
            StatusCode::OK,
            "another file's tag"
        );
        assert!(serve("../Cargo.toml", &HeaderMap::new()).is_none());
    }
}
