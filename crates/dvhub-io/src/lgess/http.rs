//! Kleinstes HTTP/1.1 für die LG-ESS-Schnittstelle: eine Anfrage je Verbindung (`Connection: close`), JSON-Körper,
//! Antwort mit `Content-Length`, `Transfer-Encoding: chunked` oder bis Verbindungsende. Mehr braucht das Gerät nicht.

use std::io;
use tokio::io::{AsyncRead, AsyncReadExt};

/// Höchstens so viele Bytes Kopf.
pub const MAX_HEAD: usize = 16 * 1024;
/// Höchstens so viele Bytes Körper (die größten Antworten des Geräts sind wenige KiB).
pub const MAX_BODY: usize = 256 * 1024;

/// Eine Antwort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Anfrage als Bytes. `host` ist der `Host`-Kopf (ohne Port, wie Browser und evcc ihn bei 443 senden).
pub fn build_request(method: &str, host: &str, path: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Kopf bis `\r\n\r\n` lesen; liefert Kopf und schon gelesenen Rest.
pub async fn read_head<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<(String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(i + 4);
            buf.truncate(i);
            let head = String::from_utf8(buf).map_err(|_| bad("HTTP-Kopf ist kein UTF-8"))?;
            return Ok((head, rest));
        }
        if buf.len() > MAX_HEAD {
            return Err(bad("HTTP-Kopf zu groß"));
        }
        let n = r.read(&mut chunk).await?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Verbindung vor Ende des HTTP-Kopfs geschlossen"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Wert eines Kopffelds (Groß-/Kleinschreibung egal).
pub fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n").skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

async fn read_more<R: AsyncRead + Unpin>(r: &mut R, buf: &mut Vec<u8>) -> io::Result<usize> {
    let mut chunk = [0u8; 4096];
    let n = r.read(&mut chunk).await?;
    buf.extend_from_slice(&chunk[..n]);
    if buf.len() > MAX_BODY + MAX_HEAD {
        return Err(bad("HTTP-Körper zu groß"));
    }
    Ok(n)
}

/// Körper nach dem Kopf lesen (`rest` = schon gelesene Bytes).
pub async fn read_body<R: AsyncRead + Unpin>(r: &mut R, head: &str, mut rest: Vec<u8>) -> io::Result<Vec<u8>> {
    if header(head, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        let mut out = Vec::new();
        loop {
            let line_end = loop {
                if let Some(i) = rest.windows(2).position(|w| w == b"\r\n") {
                    break i;
                }
                if read_more(r, &mut rest).await? == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Chunk-Länge fehlt"));
                }
            };
            let line = std::str::from_utf8(&rest[..line_end]).map_err(|_| bad("Chunk-Länge kein Text"))?;
            let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad("Chunk-Länge ungültig"))?;
            rest.drain(..line_end + 2);
            if size == 0 {
                return Ok(out);
            }
            // Ohne Überlauf prüfen: `size` kommt vom Gerät und kann beliebig groß sein.
            if size > MAX_BODY.saturating_sub(out.len()) {
                return Err(bad("HTTP-Körper zu groß"));
            }
            while rest.len() < size + 2 {
                if read_more(r, &mut rest).await? == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Chunk unvollständig"));
                }
            }
            out.extend_from_slice(&rest[..size]);
            rest.drain(..size + 2);
        }
    }
    if let Some(cl) = header(head, "content-length") {
        let n: usize = cl.parse().map_err(|_| bad("Content-Length ungültig"))?;
        if n > MAX_BODY {
            return Err(bad("HTTP-Körper zu groß"));
        }
        while rest.len() < n {
            if read_more(r, &mut rest).await? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "HTTP-Körper unvollständig"));
            }
        }
        rest.truncate(n);
        return Ok(rest);
    }
    // Ohne Länge: bis die Gegenseite schließt.
    loop {
        if rest.len() > MAX_BODY {
            return Err(bad("HTTP-Körper zu groß"));
        }
        if read_more(r, &mut rest).await? == 0 {
            return Ok(rest);
        }
    }
}

/// Ganze Antwort lesen.
pub async fn read_response<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Response> {
    let (head, rest) = read_head(r).await?;
    let status_line = head.split("\r\n").next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/1.") {
        return Err(bad("keine HTTP/1.x-Antwort"));
    }
    let status: u16 = parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| bad("HTTP-Status fehlt"))?;
    let body = if status == 204 || status == 304 || (100..200).contains(&status) { Vec::new() } else { read_body(r, &head, rest).await? };
    Ok(Response { status, body })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    async fn parse(raw: &[u8]) -> io::Result<Response> {
        let mut r = raw;
        read_response(&mut r).await
    }

    #[tokio::test]
    async fn laenge_chunked_und_bis_zum_ende() {
        let r = parse(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n{\"a\"}xx").await.unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"{\"a\""[..]));
        let r = parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n2;x=1\r\n\"}\r\n0\r\n\r\n").await.unwrap();
        assert_eq!(r.body, b"{\"a\"}");
        let r = parse(b"HTTP/1.0 405 Method Not Allowed\r\nServer: x\r\n\r\nnein").await.unwrap();
        assert_eq!((r.status, r.body.as_slice()), (405, &b"nein"[..]));
    }

    #[tokio::test]
    async fn kaputtes_wird_abgelehnt() {
        assert!(parse(b"SSH-2.0\r\n\r\n").await.is_err());
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nkurz").await.is_err());
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\n\r\n").await.is_err());
        assert!(parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n").await.is_err());
        assert!(parse(b"HTTP/1.1 200").await.is_err(), "Kopf ohne Ende");
        // Riesige Chunk-Länge: Fehler statt Überlauf/Panik (Codex 205a31b4 P2).
        assert!(parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\nffffffffffffffff\r\nx\r\n").await.is_err());
        assert!(parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffff\r\n").await.is_err());
    }

    #[test]
    fn anfrage_mit_laenge_und_close() {
        let r = String::from_utf8(build_request("PUT", "10.0.0.7", "/v1/x", b"{}")).unwrap();
        assert!(r.starts_with("PUT /v1/x HTTP/1.1\r\nHost: 10.0.0.7\r\n"), "{r}");
        assert!(r.contains("Content-Length: 2\r\n") && r.contains("Connection: close\r\n") && r.ends_with("\r\n\r\n{}"), "{r}");
    }
}
