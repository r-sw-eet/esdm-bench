//! The outbound mock (proposal 0010): stands in for every wired system on the host, records when
//! each call arrives and answers 200, or 500 on a configurable share of first attempts.

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

/// How the mock answers; the contract checks change it while the app runs.
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub enum Behaviour {
    /// 200, or 500 on the configured share of first attempts.
    #[default]
    Normal,
    Status(u16),
    /// Takes the request and never answers.
    Silent,
    /// The first call of each path gets 500, every later one 200 (the mock of the C4 scenarios).
    FirstFails,
    /// 429, 502 cut off in its body, 503 and 504 in turn, this many times for each body; then 201.
    Overloaded(usize),
    /// Like `Normal`, after a wait of so many milliseconds.
    Slow(u64),
    /// 301, 302, 303, 307, then always 308, each with the address of the system `elsewhere`, which answers 200.
    Redirects,
}

/// The system a redirect points to: a call here was followed.
pub const ELSEWHERE: &str = "elsewhere";
const OVERLOADED: [u16; 4] = [429, 502, 503, 504];
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];

#[derive(Clone, Debug)]
pub struct Call {
    pub system: String,
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub peer: String,
}

#[derive(Default)]
pub struct MockState {
    pub behaviour: Behaviour,
    /// The next calls that are taken and never answered, whatever the behaviour.
    pub hold: usize,
    /// Redirects answered since the behaviour was set.
    pub answered: usize,
    /// Every call, kept only while a contract check asks for it.
    pub record: bool,
    pub calls: Vec<Call>,
    pub fail_first: f64,
    /// Per system: (calls, answered 2xx).
    pub counts: BTreeMap<String, (u64, u64)>,
    /// First 2xx answer per string value found in a body: how a run correlates a call with its command.
    pub delivered: HashMap<String, Instant>,
    /// 2xx answers per string value found in a body: how often one command's call got through.
    pub hits: HashMap<String, u64>,
    attempts: HashMap<u64, u32>,
}

pub type Shared = Arc<Mutex<MockState>>;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct MockSummary {
    pub calls: u64,
    pub ok: u64,
    pub retried: u64,
}

fn hash(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) if s.len() <= 300 => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// Two letters of an answer, then the connection ends.
struct CutOff(Option<Pin<Box<tokio::time::Sleep>>>);

impl http_body::Body for CutOff {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        match &mut self.0 {
            None => {
                self.0 = Some(Box::pin(tokio::time::sleep(Duration::from_millis(50))));
                Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from_static(b"{\"")))))
            }
            Some(wait) => wait.as_mut().poll(cx).map(|()| Some(Err(std::io::Error::other("cut off")))),
        }
    }
}

async fn handle(State(state): State<Shared>, ConnectInfo(peer): ConnectInfo<SocketAddr>, Path((system, rest)): Path<(String, String)>, method: Method, headers: HeaderMap, body: Bytes) -> Response {
    let now = Instant::now();
    let host = headers.get("host").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    let (behaviour, held, nth) = {
        let mut s = state.lock().unwrap();
        let held = s.hold > 0;
        s.hold = s.hold.saturating_sub(1);
        if s.record {
            s.calls.push(Call {
                system: system.clone(),
                method: method.to_string(),
                path: format!("/{rest}"),
                headers: headers.iter().map(|(k, v)| (k.to_string(), String::from_utf8_lossy(v.as_bytes()).to_string())).collect(),
                body: String::from_utf8_lossy(&body).to_string(),
                peer: peer.ip().to_string(),
            });
        }
        (s.behaviour, held, s.calls.iter().filter(|c| c.system == system && c.path == format!("/{rest}")).count())
    };
    if held || behaviour == Behaviour::Silent {
        tokio::time::sleep(Duration::from_secs(600)).await;
    }
    if let Behaviour::Slow(ms) = behaviour {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    match behaviour {
        Behaviour::Overloaded(times) => {
            let mut s = state.lock().unwrap();
            let n = s.attempts.entry(hash(&body)).or_insert(0);
            *n += 1;
            let n = *n as usize;
            if n > times {
                return (StatusCode::CREATED, HeaderMap::new(), "{\"messageId\":\"bench\"}").into_response();
            }
            let code = OVERLOADED[(n - 1) % OVERLOADED.len()];
            let body = if code == 502 { Body::new(CutOff(None)) } else { Body::from("{\"error\":\"overloaded\"}") };
            return (StatusCode::from_u16(code).unwrap(), body).into_response();
        }
        Behaviour::Status(code) => return (StatusCode::from_u16(code).unwrap_or(StatusCode::OK), HeaderMap::new(), "{\"messageId\":\"bench\"}").into_response(),
        Behaviour::FirstFails if nth == 1 => return (StatusCode::INTERNAL_SERVER_ERROR, HeaderMap::new(), "{\"error\":\"mock first attempt\"}").into_response(),
        Behaviour::Redirects if system != ELSEWHERE => {
            let mut s = state.lock().unwrap();
            s.answered += 1;
            let code = REDIRECTS[s.answered.min(REDIRECTS.len()) - 1];
            let to = format!("http://{host}/{ELSEWHERE}/caught").parse().expect("an address is a header value");
            return (StatusCode::from_u16(code).unwrap(), HeaderMap::from_iter([(axum::http::header::LOCATION, to)]), "").into_response();
        }
        _ => {}
    }
    let mut s = state.lock().unwrap();
    let h = hash(&body);
    let attempt = {
        let a = s.attempts.entry(h).or_insert(0);
        *a += 1;
        *a
    };
    let fail = attempt == 1 && (h % 10_000) as f64 / 10_000.0 < s.fail_first;
    let entry = s.counts.entry(system).or_insert((0, 0));
    entry.0 += 1;
    if fail {
        return (StatusCode::INTERNAL_SERVER_ERROR, HeaderMap::new(), "{\"error\":\"mock first attempt\"}").into_response();
    }
    entry.1 += 1;
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
        let mut found = Vec::new();
        strings(&v, &mut found);
        for f in found {
            *s.hits.entry(f.clone()).or_insert(0) += 1;
            s.delivered.entry(f).or_insert(now);
        }
    }
    (StatusCode::OK, HeaderMap::new(), "{\"messageId\":\"bench\"}").into_response()
}

pub async fn start(port: u16, fail_first: f64) -> anyhow::Result<(Shared, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    let state: Shared = Arc::new(Mutex::new(MockState { fail_first, ..Default::default() }));
    let app = Router::new().route("/{system}/{*rest}", any(handle)).with_state(state.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    Ok((state, task))
}

pub fn summary(state: &Shared) -> BTreeMap<String, MockSummary> {
    let s = state.lock().unwrap();
    let retried = s.attempts.values().filter(|a| **a > 1).count() as u64;
    s.counts.iter().map(|(k, (calls, ok))| (k.clone(), MockSummary { calls: *calls, ok: *ok, retried })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_overloaded_receiver_answers_in_turn_and_recovers() {
        let port = std::net::TcpListener::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
        let (state, _task) = start(port, 0.0).await.unwrap();
        state.lock().unwrap().behaviour = Behaviour::Overloaded(5);
        let base = format!("http://127.0.0.1:{port}/postbox/smtp/email");
        let mut seen = Vec::new();
        for _ in 0..7 {
            let r = reqwest::Client::new().post(&base).body("{}").send().await.unwrap();
            seen.push((r.status().as_u16(), r.text().await.is_ok()));
        }
        assert_eq!(seen, [(429, true), (502, false), (503, true), (504, true), (429, true), (201, true), (201, true)]);
    }
}
