//! Statische Oberfläche aus `public/` (A7: Node `dvhub/public` @84694cce unverändert), Node `serveStatic` +
//! `pipeFile` in `routes-api.js`.
//!
//! Regeln wie Node:
//! * `/` → `/index.html` (die Route `GET /` mit Einrichtungs-Weiche liefert `dvhub-api`; dies ist der Rückfall),
//! * `%`-Fehler oder NUL im Pfad → 400 `bad path`, Pfad außerhalb von `public/` → 400 `bad path`,
//! * keine reguläre Datei (oder nicht zu öffnen) → 404 `not found`,
//! * Typ nach Endung (`.html`, `.js`, `.css`, `.json`, `.svg`, `.png`, `.webp`, `.ico`, sonst
//!   `application/octet-stream`), `cache-control`: HTML `no-cache` (`no-store`, wenn der Pfad `setup`/`onboarding`
//!   enthält), `/sw.js` `no-store`, JS/CSS `no-cache`, sonst keiner; Sicherheits-Kopfzeilen wie jede Antwort.
//! * Inhalt wird in Blöcken gestreamt (die Hintergrundbilder sind > 2 MB), Kopfzeilen erst, wenn die Datei offen ist.
//!
//! Noch nicht nachgebaut (`dvhub-api`): Leerlauf-Frist 30 s je Verbindung (`staticIdleTimeoutMs`).

use crate::http::{Response, SECURITY_HEADERS, text};
use axum::body::Body;
use bytes::Bytes;
use http::{HeaderValue, StatusCode, header};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, ReadBuf};

const CHUNK: usize = 64 * 1024;

/// Typ nach Endung (Node-Tabelle).
pub fn mime_for(ext: &str) -> &'static str {
    match ext {
        "html" => "text/html; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

/// `cache-control` wie Node (`None` = keine Kopfzeile).
pub fn cache_control_for(req_path: &str, ext: &str) -> Option<&'static str> {
    if ext == "html" {
        Some(if req_path.contains("setup") || req_path.contains("onboarding") { "no-store" } else { "no-cache" })
    } else if req_path == "/sw.js" {
        Some("no-store")
    } else if ext == "js" || ext == "css" {
        Some("no-cache")
    } else {
        None
    }
}

/// Prozent-Dekodierung wie `decodeURIComponent` (UTF-8, Fehler bei kaputten Folgen).
pub fn decode_uri_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = b.get(i + 1..i + 3)?;
            if !h.iter().all(u8::is_ascii_hexdigit) {
                return None; // `%+1`: JS wirft URIError, `from_str_radix` nähme das Vorzeichen
            }
            let v = u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()?;
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Pfad ungültig (Node 400 `bad path`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("bad path")]
pub struct BadPath;

/// Pfad in `public/` auflösen (Node `path.resolve(publicDir, reqPath.replace(/^\/+/, ''))` + Ausbruch-Prüfung).
pub fn resolve(public_dir: &Path, url_path: &str) -> Result<(PathBuf, String), BadPath> {
    let req_path = if url_path == "/" { "/index.html".to_string() } else { decode_uri_component(url_path).ok_or(BadPath)? };
    if req_path.contains('\0') {
        return Err(BadPath);
    }
    let mut out = public_dir.to_path_buf();
    for c in Path::new(req_path.trim_start_matches('/')).components() {
        match c {
            Component::Normal(x) => out.push(x),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() || !out.starts_with(public_dir) {
                    return Err(BadPath);
                }
            }
            Component::RootDir | Component::Prefix(_) => return Err(BadPath),
        }
    }
    if !out.starts_with(public_dir) {
        return Err(BadPath);
    }
    Ok((out, req_path))
}

/// Einen URL-Pfad (`req.uri().path()`) aus `public_dir` beantworten.
pub async fn serve(public_dir: &Path, url_path: &str) -> Response {
    let (file, req_path) = match resolve(public_dir, url_path) {
        Ok(x) => x,
        Err(BadPath) => return text(StatusCode::BAD_REQUEST, "bad path"),
    };
    match tokio::fs::metadata(&file).await {
        Ok(m) if m.is_file() => {}
        _ => return text(StatusCode::NOT_FOUND, "not found"),
    }
    let Ok(f) = tokio::fs::File::open(&file).await else { return text(StatusCode::NOT_FOUND, "not found") };
    let ext = file.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    let mut r = Response::new(Body::new(FileBody { file: f, done: false }));
    for (k, v) in SECURITY_HEADERS {
        if let (Ok(name), Ok(val)) = (header::HeaderName::try_from(*k), HeaderValue::from_str(v)) {
            r.headers_mut().insert(name, val);
        }
    }
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime_for(&ext)));
    if let Some(cc) = cache_control_for(&req_path, &ext) {
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cc));
    }
    r
}

/// Datei als Body in Blöcken.
struct FileBody {
    file: tokio::fs::File,
    done: bool,
}

impl http_body::Body for FileBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        if self.done {
            return Poll::Ready(None);
        }
        let mut buf = vec![0u8; CHUNK];
        let mut rb = ReadBuf::new(&mut buf);
        match Pin::new(&mut self.file).poll_read(cx, &mut rb) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
            Poll::Ready(Ok(())) => {
                let n = rb.filled().len();
                if n == 0 {
                    self.done = true;
                    return Poll::Ready(None);
                }
                buf.truncate(n);
                Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from(buf)))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    /// Node: `decodeURIComponent('/%+1')` wirft URIError → 400 `bad path`.
    #[test]
    fn prozent_mit_vorzeichen_ist_bad_path() {
        let p = Path::new("/app/public");
        assert_eq!(resolve(p, "/%+1"), Err(BadPath));
        assert_eq!(decode_uri_component("%+1"), None);
        assert_eq!(decode_uri_component("%2b").as_deref(), Some("+"));
    }

    #[test]
    fn pfade_wie_node() {
        let p = Path::new("/app/public");
        assert_eq!(resolve(p, "/").map(|x| x.0), Ok(PathBuf::from("/app/public/index.html")));
        assert_eq!(resolve(p, "/vendor/leaflet/leaflet.js").map(|x| x.0), Ok(PathBuf::from("/app/public/vendor/leaflet/leaflet.js")));
        assert_eq!(resolve(p, "/a/../b.js").map(|x| x.0), Ok(PathBuf::from("/app/public/b.js")));
        assert_eq!(resolve(p, "/../config.json"), Err(BadPath));
        assert_eq!(resolve(p, "/%2e%2e/config.json"), Err(BadPath));
        assert_eq!(resolve(p, "/%E0%A4%A"), Err(BadPath), "kaputte %-Folge");
        assert_eq!(resolve(p, "/x%00.js"), Err(BadPath), "NUL");
        assert_eq!(cache_control_for("/setup.html", "html"), Some("no-store"));
        assert_eq!(cache_control_for("/index.html", "html"), Some("no-cache"));
        assert_eq!(cache_control_for("/sw.js", "js"), Some("no-store"));
        assert_eq!(cache_control_for("/x.png", "png"), None);
        assert_eq!(mime_for("woff2"), "application/octet-stream");
    }

    #[tokio::test]
    async fn liefert_datei_mit_kopfzeilen() {
        let dir = std::env::temp_dir().join(format!("dvhub-statik-{}", std::process::id()));
        tokio::fs::create_dir_all(dir.join("sub")).await.expect("mkdir");
        let big = vec![b'x'; CHUNK * 2 + 17];
        tokio::fs::write(dir.join("sub/app.js"), &big).await.expect("schreiben");
        let r = serve(&dir, "/sub/app.js").await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get(header::CONTENT_TYPE).map(|v| v.as_bytes()), Some(&b"application/javascript; charset=utf-8"[..]));
        assert_eq!(r.headers().get(header::CACHE_CONTROL).map(|v| v.as_bytes()), Some(&b"no-cache"[..]));
        assert!(r.headers().get("content-security-policy").is_some());
        let body = r.into_body().collect().await.expect("body").to_bytes();
        assert_eq!(body.len(), big.len());
        assert_eq!(serve(&dir, "/sub").await.status(), StatusCode::NOT_FOUND, "Ordner ist keine Datei");
        assert_eq!(serve(&dir, "/fehlt.css").await.status(), StatusCode::NOT_FOUND);
        assert_eq!(serve(&dir, "/../etc/passwd").await.status(), StatusCode::BAD_REQUEST);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
