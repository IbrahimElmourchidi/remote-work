//! Files between phone and computer, over HTTP with the phone's token.
//!
//! A paired phone controls the mouse and keyboard, so it can already reach
//! every file its user can. These requests only make that comfortable.

use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::extract::Query;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use protocol::{FileEntry, FileList};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const MAX_ENTRIES: usize = 5000;

#[derive(serde::Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    pub path: String,
}

#[derive(serde::Deserialize)]
pub struct UploadQuery {
    pub name: String,
    /// Empty = the downloads folder.
    #[serde(default)]
    pub dir: String,
}

type Failure = (StatusCode, String);

fn failure(e: std::io::Error) -> Failure {
    let code = match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        std::io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let text = match code {
        StatusCode::NOT_FOUND => "It does not exist anymore.".into(),
        StatusCode::FORBIDDEN => "This computer does not allow it.".into(),
        _ => e.to_string(),
    };
    (code, text)
}

pub fn downloads() -> PathBuf {
    dirs::download_dir().or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir)
}

fn places() -> Vec<(String, String)> {
    let named = [
        ("Home", dirs::home_dir()),
        ("Downloads", dirs::download_dir()),
        ("Desktop", dirs::desktop_dir()),
        ("Documents", dirs::document_dir()),
        ("Pictures", dirs::picture_dir()),
        ("Videos", dirs::video_dir()),
    ];
    named
        .into_iter()
        .filter_map(|(name, p)| Some((name.to_string(), p.filter(|p| p.is_dir())?.display().to_string())))
        .collect()
}

pub async fn list(Query(q): Query<PathQuery>) -> Response {
    let listed = tokio::task::spawn_blocking(move || {
        let dir = if q.path.is_empty() { dirs::home_dir().unwrap_or_default() } else { PathBuf::from(q.path) };
        list_dir(&dir)
    });
    match listed.await {
        Ok(Ok(l)) => axum::Json(l).into_response(),
        Ok(Err(e)) => failure(e).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn list_dir(dir: &Path) -> std::io::Result<FileList> {
    let mut entries: Vec<FileEntry> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            // Follows links; broken ones are left out.
            let meta = std::fs::metadata(e.path()).ok()?;
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            Some(FileEntry {
                name,
                dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified: modified.map_or(0, |d| d.as_secs()),
            })
        })
        .take(MAX_ENTRIES)
        .collect();
    entries.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
    Ok(FileList {
        path: dir.display().to_string(),
        parent: dir.parent().map(|p| p.display().to_string()),
        entries,
        places: places(),
    })
}

/// Sends a file; `Range: bytes=N-` continues a download that was cut off.
pub async fn download(Query(q): Query<PathQuery>, headers: HeaderMap) -> Response {
    let open = async {
        // Asked before opening: opening a pipe waits for whoever writes to it.
        if !tokio::fs::metadata(&q.path).await?.is_file() {
            return Err(std::io::Error::other("This is not a file."));
        }
        let mut f = tokio::fs::File::open(&q.path).await?;
        let meta = f.metadata().await?;
        let start = range_start(&headers).filter(|s| *s <= meta.len());
        if let Some(s) = start {
            f.seek(SeekFrom::Start(s)).await?;
        }
        Ok((f, meta.len(), start))
    };
    let (file, size, start) = match open.await {
        Ok(o) => o,
        Err(e) => return failure(e).into_response(),
    };
    let from = start.unwrap_or(0);
    // Stops at the size announced, even if the file grows meanwhile.
    let body = Body::from_stream(tokio_util::io::ReaderStream::with_capacity(file.take(size - from), 64 * 1024));
    let mut res = Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, size - from);
    if start.is_some() {
        res = res
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {from}-{}/{size}", size.saturating_sub(1)));
    }
    res.body(body).unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())
}

fn range_start(headers: &HeaderMap) -> Option<u64> {
    headers.get(header::RANGE)?.to_str().ok()?.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()
}

/// Saves the request's body as a new file; never replaces one.
pub async fn upload(Query(q): Query<UploadQuery>, body: Body) -> Result<(PathBuf, u64), Failure> {
    let name = clean_name(&q.name).ok_or((StatusCode::BAD_REQUEST, "The file needs a name.".to_string()))?;
    let dir = if q.dir.is_empty() { downloads() } else { PathBuf::from(q.dir) };
    tokio::fs::create_dir_all(&dir).await.map_err(failure)?;
    let part = dir.join(format!(".{}.part", crate::config::random_hex(6)));
    let mut size = 0;
    let write = async {
        let mut f = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&part).await.map_err(failure)?;
        let mut chunks = body.into_data_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|e| (StatusCode::BAD_REQUEST, format!("The phone stopped sending: {e}")))?;
            size += chunk.len() as u64;
            f.write_all(&chunk).await.map_err(failure)?;
        }
        f.flush().await.map_err(failure)?;
        f.sync_all().await.map_err(failure)
    };
    // Also when the connection is lost and this function is never finished.
    let cleanup = RemoveOnDrop(&part);
    write.await?;
    let target = free_name(&dir, &name);
    tokio::fs::rename(&part, &target).await.map_err(failure)?;
    std::mem::forget(cleanup);
    Ok((target, size))
}

struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

/// Only a name, never a path, that every system accepts.
fn clean_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { '_' } else { c })
        .take(120)
        .collect();
    let name = name.trim().trim_end_matches('.').trim_start_matches('.').trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// "photo.jpg", or "photo (2).jpg" when that exists.
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    std::iter::once(dir.join(name))
        .chain((2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))))
        .find(|p| p.symlink_metadata().is_err())
        .expect("endless names")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn upload_list_download() {
        let dir = std::env::temp_dir().join(format!("rw-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let up = |body: Body| {
            upload(Query(UploadQuery { name: "../a/note.txt".into(), dir: dir.display().to_string() }), body)
        };
        let (first, size) = up(Body::from("hello")).await.unwrap();
        assert_eq!((first.clone(), size), (dir.join("_a_note.txt"), 5));
        assert_eq!(up(Body::from("again")).await.unwrap().0, dir.join("_a_note (2).txt"));
        // Cut off in the middle: nothing is left behind.
        let cut = futures_util::stream::iter([Ok("half"), Err(std::io::Error::other("lost"))]);
        assert!(up(Body::from_stream(cut)).await.is_err());

        let l = list_dir(&dir).unwrap();
        let names: Vec<_> = l.entries.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect();
        assert_eq!(names, [("folder", true, 0), ("_a_note (2).txt", false, 5), ("_a_note.txt", false, 5)]);

        let get = |range: Option<&str>| {
            let mut h = HeaderMap::new();
            if let Some(r) = range {
                h.insert(header::RANGE, r.parse().unwrap());
            }
            download(Query(PathQuery { path: first.display().to_string() }), h)
        };
        let read = async |r: Response| (r.status().as_u16(), axum::body::to_bytes(r.into_body(), 100).await.unwrap());
        assert_eq!(read(get(None).await).await, (200, "hello".into()));
        assert_eq!(read(get(Some("bytes=3-")).await).await, (206, "lo".into()));
        let missing = download(Query(PathQuery { path: "/no/such/file".into() }), HeaderMap::new()).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names() {
        assert_eq!(clean_name(" a:b?.txt ").as_deref(), Some("a_b_.txt"));
        assert_eq!(clean_name("..").as_deref(), None);
        assert_eq!(clean_name(".bashrc").as_deref(), Some("bashrc"));
        assert_eq!(clean_name("صورة 1.png").as_deref(), Some("صورة 1.png"));
    }
}
