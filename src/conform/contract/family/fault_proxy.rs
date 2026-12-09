//! A TCP relay between the worker and a store: it cuts feed calls on demand, or delays every request.

use anyhow::{Context, Result};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Wire {
    /// EventSourcingDB over HTTP/1.1: the feed is `observe-events`.
    Esdb,
    /// PostgreSQL: every query after the login. The todo worker only reads, so each one belongs to its feeds.
    Postgres,
    /// Never cut: some requests wait, so one worker's step is written after the other worker moved on.
    Jitter,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Pass,
    /// The feed request is swallowed and the connection closed; open feeds are closed at once.
    CutRequest,
    /// The answer is let through up to the middle of its body, then the connection is closed.
    CutBody,
    /// Like `CutBody`, after one body byte: no event ever arrives whole, so the feed makes no progress.
    CutBodyStart,
    /// The connections that are open now stay open and pass no byte any more; new ones work.
    SilenceOpen,
}

#[derive(Debug, Default)]
pub struct Counts {
    /// Feed requests seen; with `Jitter` every request.
    pub feeds: AtomicUsize,
    pub request_cuts: AtomicUsize,
    pub body_cuts: AtomicUsize,
    pub open_cuts: AtomicUsize,
    pub silenced: AtomicUsize,
}

pub struct FaultProxy {
    pub port: u16,
    pub counts: Arc<Counts>,
    mode: watch::Sender<Mode>,
    task: tokio::task::JoinHandle<()>,
}

impl FaultProxy {
    pub async fn start(bind_ip: &str, upstream: String, wire: Wire) -> Result<FaultProxy> {
        let listener = TcpListener::bind((bind_ip, 0)).await.with_context(|| format!("bind the fault proxy on {bind_ip}"))?;
        let port = listener.local_addr()?.port();
        let counts = Arc::new(Counts::default());
        let (mode, rx) = watch::channel(Mode::Pass);
        let shared = counts.clone();
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let (upstream, counts, rx) = (upstream.clone(), shared.clone(), rx.clone());
                tokio::spawn(async move {
                    if let Ok(server) = TcpStream::connect(&upstream).await {
                        let _ = relay(client, server, wire, rx, &counts).await;
                    }
                });
            }
        });
        Ok(FaultProxy { port, counts, mode, task })
    }

    pub fn set(&self, mode: Mode) {
        self.mode.send_replace(mode);
    }
}

impl Drop for FaultProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Every second cut resets the connection, the others close it.
fn cut(client: &TcpStream, counter: &AtomicUsize) {
    if counter.fetch_add(1, Ordering::Relaxed) % 2 == 1 {
        let _ = client.set_zero_linger();
    }
}

async fn relay(mut client: TcpStream, mut server: TcpStream, wire: Wire, mut mode: watch::Receiver<Mode>, counts: &Counts) -> std::io::Result<()> {
    let (mut up, mut down) = (vec![0u8; 65536], vec![0u8; 65536]);
    let mut logged_in = wire != Wire::Postgres;
    let mut feed = false;
    let mut in_body = wire == Wire::Postgres;
    mode.mark_unchanged();
    loop {
        tokio::select! {
            changed = mode.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let now = *mode.borrow_and_update();
                if now == Mode::SilenceOpen {
                    counts.silenced.fetch_add(1, Ordering::Relaxed);
                    // Both sockets stay open until the proxy ends.
                    while mode.changed().await.is_ok() {}
                    return Ok(());
                }
                if feed && now == Mode::CutRequest {
                    cut(&client, &counts.open_cuts);
                    return Ok(());
                }
            }
            n = client.read(&mut up) => {
                let n = n?;
                if n == 0 {
                    return Ok(());
                }
                if logged_in && is_feed_request(wire, &up[..n]) {
                    counts.feeds.fetch_add(1, Ordering::Relaxed);
                    if *mode.borrow() == Mode::CutRequest {
                        cut(&client, &counts.request_cuts);
                        return Ok(());
                    }
                    feed = true;
                    in_body = wire == Wire::Postgres;
                } else if wire == Wire::Esdb && is_request(&up[..n]) {
                    feed = false;
                }
                if wire == Wire::Jitter {
                    tokio::time::sleep(jitter(counts.feeds.fetch_add(1, Ordering::Relaxed))).await;
                }
                server.write_all(&up[..n]).await?;
            }
            n = server.read(&mut down) => {
                let n = n?;
                if n == 0 {
                    return Ok(());
                }
                logged_in = logged_in || ready_for_query(&down[..n]);
                let now = *mode.borrow();
                if feed && matches!(now, Mode::CutBody | Mode::CutBodyStart) {
                    if let Some(keep) = body_cut(&down[..n], in_body, now) {
                        client.write_all(&down[..keep]).await?;
                        client.flush().await?;
                        // The half body must arrive before a reset may discard it.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        cut(&client, &counts.body_cuts);
                        return Ok(());
                    }
                }
                in_body = in_body || head_end(&down[..n]).is_some();
                client.write_all(&down[..n]).await?;
            }
        }
    }
}

/// One request in seven waits 250 ms, the others up to 4 ms: one worker stalls inside a step while the other
/// takes several. The same sequence on every run.
fn jitter(request: usize) -> Duration {
    let h = (request as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
    Duration::from_millis(if h.is_multiple_of(7) { 250 } else { h % 5 })
}

/// The request line, whatever the method: some clients read with `QUERY` instead of `POST`.
fn request_line(b: &[u8]) -> Option<String> {
    let line = String::from_utf8_lossy(&b[..b.windows(2).position(|w| w == b"\r\n")?]).to_string();
    line.contains(" HTTP/1.").then_some(line)
}

fn is_request(b: &[u8]) -> bool {
    request_line(b).is_some()
}

fn is_feed_request(wire: Wire, b: &[u8]) -> bool {
    match wire {
        Wire::Esdb => request_line(b).is_some_and(|l| l.contains("/observe-events")),
        Wire::Postgres => matches!(b.first(), Some(b'Q' | b'P' | b'B')),
        Wire::Jitter => false,
    }
}

/// PostgreSQL's ReadyForQuery ends the login.
fn ready_for_query(b: &[u8]) -> bool {
    b.len() >= 6 && b[b.len() - 6..b.len() - 1] == [b'Z', 0, 0, 0, 5]
}

fn head_end(b: &[u8]) -> Option<usize> {
    b.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// How much of this chunk goes through before the cut; None while it holds no body byte to cut in.
fn body_cut(b: &[u8], in_body: bool, mode: Mode) -> Option<usize> {
    let from = if in_body { 0 } else { head_end(b)? };
    let body = b.len() - from;
    (body >= 2).then_some(from + if mode == Mode::CutBodyStart { 1 } else { body / 2 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_feed_request_is_cut() {
        assert!(is_feed_request(Wire::Esdb, b"POST /api/v1/observe-events HTTP/1.1\r\nhost: x\r\n"));
        assert!(is_feed_request(Wire::Esdb, b"QUERY /api/v2/data/observe-events HTTP/1.1\r\nhost: x\r\n"));
        assert!(!is_feed_request(Wire::Esdb, b"POST /api/v1/read-events HTTP/1.1\r\nhost: x\r\n"));
        assert!(is_feed_request(Wire::Postgres, b"P\0\0\0\x10"));
        assert!(!is_feed_request(Wire::Postgres, b"p\0\0\0\x10"));
        assert!(ready_for_query(b"S\0\0\0\x04Z\0\0\0\x05I"));
    }

    #[test]
    fn the_cut_lands_inside_the_body() {
        assert_eq!(body_cut(b"HTTP/1.1 200 OK\r\n\r\n", false, Mode::CutBody), None);
        assert_eq!(body_cut(b"HTTP/1.1 200 OK\r\n\r\nabcd", false, Mode::CutBody), Some(21));
        assert_eq!(body_cut(b"abcd", true, Mode::CutBody), Some(2));
        assert_eq!(body_cut(b"abcd", true, Mode::CutBodyStart), Some(1));
    }

    async fn upstream(answer: &'static [u8]) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    if s.read(&mut [0u8; 1024]).await.unwrap_or(0) > 0 {
                        let _ = s.write_all(answer).await;
                    }
                });
            }
        });
        addr
    }

    async fn ask(port: u16) -> Vec<u8> {
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c.write_all(b"POST /api/v1/observe-events HTTP/1.1\r\n\r\n").await.unwrap();
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out).await;
        out
    }

    #[tokio::test]
    async fn the_proxy_passes_cuts_the_request_and_cuts_the_body() {
        let answer = b"HTTP/1.1 200 OK\r\n\r\nabcdefgh";
        let p = FaultProxy::start("127.0.0.1", upstream(answer).await, Wire::Esdb).await.unwrap();
        assert_eq!(ask(p.port).await, answer);
        p.set(Mode::CutRequest);
        assert!(ask(p.port).await.is_empty());
        p.set(Mode::CutBody);
        assert_eq!(ask(p.port).await, &answer[..23]);
        p.set(Mode::Pass);
        assert_eq!(ask(p.port).await, answer);
        let mut open = TcpStream::connect(("127.0.0.1", p.port)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        p.set(Mode::SilenceOpen);
        let start = std::time::Instant::now();
        while p.counts.silenced.load(Ordering::Relaxed) == 0 && start.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(ask(p.port).await, answer);
        open.write_all(b"POST /api/v1/observe-events HTTP/1.1\r\n\r\n").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), open.read(&mut [0u8; 64])).await.is_err(), "the silenced connection answered or was closed");
        assert_eq!((p.counts.request_cuts.load(Ordering::Relaxed), p.counts.body_cuts.load(Ordering::Relaxed)), (1, 1));
    }
}
