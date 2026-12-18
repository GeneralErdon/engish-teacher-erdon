//! The UI's files (`VT_UI_DIR`), served after every API route, `index.html` for a folder: as
//! Starlette's `StaticFiles(directory=ui_dir, html=True)` mounted at `/` served them.

use std::fs;
use std::path::{Path, PathBuf};

use axum::response::{IntoResponse, Response};
use http::header::{ALLOW, CONTENT_TYPE};
use http::{HeaderValue, Method, StatusCode};

use super::errors::ApiError;

/// What a request for the UI's files gets.
enum Found {
    File(PathBuf, StatusCode),
    /// A folder asked for without its trailing slash.
    Redirect,
    Missing,
}

/// The answer for `path` (percent-decoded) in `folder`. `redirect` builds the URL of a folder
/// with its slash added.
pub(crate) async fn serve(
    folder: PathBuf,
    method: &Method,
    path: String,
    redirect: impl FnOnce(String) -> Response,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        let mut response = ApiError::Detail(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method Not Allowed".to_owned(),
        )
        .into_response();
        response
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    let wanted = path.clone();
    let found = tokio::task::spawn_blocking(move || find(&folder, &wanted))
        .await
        .unwrap_or(Found::Missing);
    match found {
        Found::Redirect => redirect(format!("{path}/")),
        Found::Missing => {
            ApiError::Detail(StatusCode::NOT_FOUND, "Not Found".to_owned()).into_response()
        }
        Found::File(file, status) => {
            let Ok(bytes) = tokio::task::spawn_blocking({
                let file = file.clone();
                move || fs::read(file)
            })
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("interrupted"))) else {
                return ApiError::Detail(StatusCode::NOT_FOUND, "Not Found".to_owned())
                    .into_response();
            };
            let mut response = (status, bytes).into_response();
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(media_type(&file)));
            response
        }
    }
}

/// Starlette's lookup: the path normalised (`.` and `..` resolved), never outside the folder
/// once links are resolved, a folder's `index.html`, else the folder's `404.html`.
fn find(folder: &Path, path: &str) -> Found {
    let Some(relative) = normalised(path) else {
        return Found::Missing;
    };
    match lookup(folder, &relative) {
        Some((file, metadata)) if metadata.is_file() => return Found::File(file, StatusCode::OK),
        Some((_, metadata)) if metadata.is_dir() => {
            if let Some((index, metadata)) = lookup(folder, &relative.join("index.html"))
                && metadata.is_file()
            {
                if !path.ends_with('/') {
                    return Found::Redirect;
                }
                return Found::File(index, StatusCode::OK);
            }
        }
        _ => {}
    }
    match lookup(folder, Path::new("404.html")) {
        Some((page, metadata)) if metadata.is_file() => Found::File(page, StatusCode::NOT_FOUND),
        _ => Found::Missing,
    }
}

/// `os.path.normpath` of the path's segments; `None` for a NUL.
fn normalised(path: &str) -> Option<PathBuf> {
    if path.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Some(if parts.is_empty() {
        PathBuf::from(".")
    } else {
        parts.iter().collect()
    })
}

/// The file or folder at `relative` inside `folder`, if it is there and stays inside once links
/// are resolved.
fn lookup(folder: &Path, relative: &Path) -> Option<(PathBuf, fs::Metadata)> {
    let root = fs::canonicalize(folder).ok()?;
    let full = fs::canonicalize(folder.join(relative)).ok()?;
    if !full.starts_with(&root) {
        return None;
    }
    let metadata = fs::metadata(&full).ok()?;
    Some((full, metadata))
}

/// Python's `mimetypes` guess, `application/octet-stream` when it has none (as Starlette's
/// `FileResponse`), with `charset=utf-8` on text.
fn media_type(file: &Path) -> &'static str {
    let extension = file
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "xml" => "text/xml; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "wav" => "audio/vnd.wave",
        "mp3" => "audio/mpeg",
        "pdf" => "application/pdf",
        "csv" => "text/csv; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
