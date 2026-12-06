//! The outbound mock (proposal 0010): stands in for every wired system on the host, records when
//! each call arrives and answers 200, or 500 on a configurable share of first attempts.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::any;
use axum::Router;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Default)]
pub struct MockState {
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

async fn handle(State(state): State<Shared>, Path((system, _rest)): Path<(String, String)>, body: Bytes) -> impl IntoResponse {
    let now = Instant::now();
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
        return (StatusCode::INTERNAL_SERVER_ERROR, "{\"error\":\"mock first attempt\"}");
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
    (StatusCode::OK, "{\"messageId\":\"bench\"}")
}

pub async fn start(port: u16, fail_first: f64) -> anyhow::Result<(Shared, tokio::task::JoinHandle<()>)> {
    let state: Shared = Arc::new(Mutex::new(MockState { fail_first, ..Default::default() }));
    let app = Router::new().route("/{system}/{*rest}", any(handle)).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((state, task))
}

pub fn summary(state: &Shared) -> BTreeMap<String, MockSummary> {
    let s = state.lock().unwrap();
    let retried = s.attempts.values().filter(|a| **a > 1).count() as u64;
    s.counts.iter().map(|(k, (calls, ok))| (k.clone(), MockSummary { calls: *calls, ok: *ok, retried })).collect()
}
