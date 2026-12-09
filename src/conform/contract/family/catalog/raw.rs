//! One HTTP/1.1 exchange written by hand: bytes, header values and body framing that a client library does not send.

use super::lab::Ans;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub enum Framing {
    Length,
    Chunked,
}

/// `http://host:port` as `host:port`.
pub fn address(base: &str) -> &str {
    base.trim_start_matches("http://").trim_end_matches('/')
}

pub fn head(path: &str, headers: &[(&str, &[u8])], framing: &str) -> Vec<u8> {
    let mut out = format!("POST /{path} HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\nconnection: close\r\n{framing}\r\n").into_bytes();
    for (k, v) in headers {
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// Sends the body while it reads, so an answer that comes before the last byte is seen.
pub async fn post(base: &str, path: &str, headers: &[(&str, &[u8])], body: &[u8], framing: Framing, timeout: Duration) -> Ans {
    let t = Instant::now();
    let mut seen = Vec::new();
    let exchange = async {
        let (mut read, mut write) = TcpStream::connect(address(base)).await?.into_split();
        let mut request = head(path, headers, &match framing {
            Framing::Length => format!("content-length: {}", body.len()),
            Framing::Chunked => "transfer-encoding: chunked".to_string(),
        });
        match framing {
            Framing::Length => request.extend_from_slice(body),
            Framing::Chunked => {
                for part in body.chunks(65536) {
                    request.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
                    request.extend_from_slice(part);
                    request.extend_from_slice(b"\r\n");
                }
                request.extend_from_slice(b"0\r\n\r\n");
            }
        }
        // A server that has its answer ready may close while the body is still on its way. The write side stays open until the end.
        let send = async {
            for part in request.chunks(65536) {
                if write.write_all(part).await.is_err() {
                    break;
                }
            }
            std::future::pending::<()>().await
        };
        let receive = async {
            let mut b = [0u8; 16384];
            loop {
                match read.read(&mut b).await {
                    Ok(n) if n > 0 => seen.extend_from_slice(&b[..n]),
                    end => return end.map(|_| ()),
                }
                if parse(&seen).is_some_and(|a| a.whole) {
                    return Ok(());
                }
            }
        };
        tokio::select! {
            _ = send => Ok(()),
            end = receive => end,
        }
    };
    let failed = match tokio::time::timeout(timeout, exchange).await {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("the time was up".to_string()),
    };
    let secs = t.elapsed().as_secs_f64();
    match parse(&seen).filter(|a| a.whole || failed.is_none()) {
        Some(a) => Ans { status: a.status, body: serde_json::from_str(&a.body).unwrap_or(Value::Null), raw: a.body, headers: a.headers, secs },
        None => Ans { status: 0, body: Value::Null, raw: format!("no answer after {secs:.0} s: {}", failed.unwrap_or_else(|| "the connection was closed".into())), headers: BTreeMap::new(), secs },
    }
}

struct Parsed {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
    whole: bool,
}

fn parse(seen: &[u8]) -> Option<Parsed> {
    let end = seen.windows(4).position(|w| w == b"\r\n\r\n")?;
    let text = String::from_utf8_lossy(&seen[..end]).to_string();
    let mut lines = text.split("\r\n");
    let status: u16 = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    if status == 100 {
        return parse(&seen[end + 4..]);
    }
    let headers: BTreeMap<String, String> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).collect();
    let rest = &seen[end + 4..];
    let (body, whole) = if headers.get("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked")) {
        unchunk(rest)
    } else {
        match headers.get("content-length").and_then(|n| n.parse::<usize>().ok()) {
            Some(n) => (rest[..rest.len().min(n)].to_vec(), rest.len() >= n),
            None => (rest.to_vec(), false),
        }
    };
    Some(Parsed { status, headers, body: String::from_utf8_lossy(&body).to_string(), whole })
}

fn unchunk(mut rest: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    while let Some(line) = rest.windows(2).position(|w| w == b"\r\n") {
        let size = String::from_utf8_lossy(&rest[..line]);
        let Ok(n) = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16) else { return (out, false) };
        if n == 0 {
            return (out, true);
        }
        let from = line + 2;
        if rest.len() < from + n + 2 {
            return (out, false);
        }
        out.extend_from_slice(&rest[from..from + n]);
        rest = &rest[from + n + 2..];
    }
    (out, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_read_whole_or_known_to_be_cut() {
        let a = parse(b"HTTP/1.1 200 OK\r\nX-Correlation-Id: c1\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!((a.status, a.body.as_str(), a.whole, a.headers["x-correlation-id"].as_str()), (200, "{}", true, "c1"));
        assert!(!parse(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}").unwrap().whole);
        let chunked = parse(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 413 X\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n1\r\n}\r\n0\r\n\r\n").unwrap();
        assert_eq!((chunked.status, chunked.body.as_str(), chunked.whole), (413, "{}", true));
        assert!(parse(b"HTTP/1.1 200 OK\r\n").is_none());
    }

    #[tokio::test]
    async fn an_early_answer_is_seen_and_a_chunked_body_arrives() {
        use axum::{body::Bytes, extract::DefaultBodyLimit, routing::post as on, Router};
        let app = Router::new().route("/len", on(|b: Bytes| async move { b.len().to_string() })).layer(DefaultBodyLimit::max(1_048_576));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let s = Duration::from_secs(10);
        assert_eq!(post(&base, "len", &[], &vec![b' '; 200_000], Framing::Chunked, s).await.raw, "200000");
        assert_eq!(post(&base, "len", &[], &vec![b' '; 1_048_576], Framing::Length, s).await.raw, "1048576");
        assert_eq!(post(&base, "len", &[], &vec![b' '; 17 * 1_048_576], Framing::Length, s).await.status, 413);
    }
}
