//! The neutral HTTP client: placeholders, paging, signing. Every target is driven through this
//! one code path, so client overhead is the same for all of them.

use anyhow::{anyhow, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

pub struct Api {
    pub client: reqwest::Client,
    pub base: String,
    pub secret: String,
    pub captures: RwLock<HashMap<String, String>>,
    /// Captures that can never arrive: their command failed or their await timed out.
    pub dead: RwLock<HashSet<String>>,
    /// Bumped whenever a command answers or an await resolves; the stall guard watches it.
    pub progress: AtomicU64,
    /// Set by the stall guard: every wait gives up at once.
    pub halt: AtomicBool,
    /// Set with `halt` when the phase hit its time cap rather than going quiet.
    pub capped: AtomicBool,
    /// Captures a later match tried to set to a different value (the first value is kept).
    pub clashes: Mutex<Vec<Clash>>,
    /// Names lost because a command got no answer in time: the app may have done it all the same.
    unanswered: RwLock<HashSet<String>>,
    /// What each command in flight waits for, by its number.
    waiting: Mutex<BTreeMap<u64, Waiting>>,
    /// What was waited for when the run was halted.
    pub stuck: Mutex<String>,
}

/// How long a command or a query may take to answer.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub enum WaitFor {
    /// Names that earlier commands set.
    Names(Vec<String>),
    /// A row on the read side.
    Row(String),
    Answer,
}

struct Waiting {
    kind: String,
    since: Instant,
    what: WaitFor,
}

/// The app did get the request, or may have, and did not answer within the limit.
pub fn is_unanswered(e: &anyhow::Error) -> bool {
    e.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_timeout() && !e.is_connect())
}

/// Two matches named different rows for one capture: the row kept and the one left out.
#[derive(Debug, Clone, PartialEq)]
pub struct Clash {
    pub capture: String,
    pub kept: String,
    pub later: String,
}

pub struct Answer {
    pub status: u16,
    pub body: Value,
    pub raw: String,
}

impl Api {
    pub fn new(base: &str, secret: &str, concurrency: usize) -> Result<Api> {
        Api::with_answer_limit(base, secret, concurrency, ANSWER_LIMIT)
    }

    pub fn with_answer_limit(base: &str, secret: &str, concurrency: usize, limit: Duration) -> Result<Api> {
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(concurrency * 2)
            .timeout(limit)
            .tcp_nodelay(true)
            .build()?;
        Ok(Api { client, base: base.trim_end_matches('/').to_string(), secret: secret.to_string(), captures: RwLock::new(HashMap::new()), dead: Default::default(), progress: AtomicU64::new(0), halt: AtomicBool::new(false), capped: AtomicBool::new(false), clashes: Default::default(), unanswered: Default::default(), waiting: Default::default(), stuck: Default::default() })
    }

    /// Set-if-absent: the first value wins. A different later value is a clash, counted and kept out.
    pub fn capture(&self, name: &str, value: &str) {
        let mut caps = self.captures.write().unwrap();
        match caps.get(name) {
            None => {
                caps.insert(name.to_string(), value.to_string());
            }
            Some(kept) if kept != value => {
                eprintln!("  capture clash (ambiguous await or duplicate rows): {name} stays {kept}, a later match named {value}");
                self.clashes.lock().unwrap().push(Clash { capture: name.to_string(), kept: kept.clone(), later: value.to_string() });
            }
            Some(_) => {}
        }
    }

    pub fn clash_count(&self) -> u64 {
        self.clashes.lock().unwrap().len() as u64
    }

    /// The nth clash of the run, counted from 0.
    pub fn clash_at(&self, n: u64) -> Option<Clash> {
        self.clashes.lock().unwrap().get(n as usize).cloned()
    }

    pub fn kill(&self, name: &str) {
        if self.lookup(name).is_none() {
            self.dead.write().unwrap().insert(name.to_string());
        }
    }

    pub fn is_dead(&self, name: &str) -> bool {
        self.dead.read().unwrap().contains(name)
    }

    pub fn mark_unanswered(&self, name: &str) {
        self.unanswered.write().unwrap().insert(name.to_string());
    }

    pub fn is_unanswered_name(&self, name: &str) -> bool {
        self.unanswered.read().unwrap().contains(name)
    }

    pub fn waits_for(&self, seq: u64, kind: &str, what: WaitFor) {
        self.waiting.lock().unwrap().insert(seq, Waiting { kind: kind.to_string(), since: Instant::now(), what });
    }

    pub fn waits_no_more(&self, seq: u64) {
        self.waiting.lock().unwrap().remove(&seq);
    }

    /// What the commands in flight wait for: a count per sort of wait, and the one that waits longest.
    pub fn waiting_text(&self) -> String {
        let w = self.waiting.lock().unwrap();
        let part = |sort: &str, fits: fn(&WaitFor) -> bool| {
            let n = w.values().filter(|x| fits(&x.what)).count();
            let (seq, oldest) = w.iter().filter(|(_, x)| fits(&x.what)).min_by_key(|(_, x)| x.since)?;
            let detail = match &oldest.what {
                WaitFor::Names(names) => names.iter().find(|n| self.lookup(n).is_none()).cloned().unwrap_or_default(),
                WaitFor::Row(row) => row.clone(),
                WaitFor::Answer => "its POST".into(),
            };
            Some(format!("{n} for {sort} (longest #{seq} {}, {} s: {detail})", oldest.kind, oldest.since.elapsed().as_secs()))
        };
        let parts: Vec<String> = [
            part("an answer of the app", |x| matches!(x, WaitFor::Answer)),
            part("a row on the read side", |x| matches!(x, WaitFor::Row(_))),
            part("an earlier command", |x| matches!(x, WaitFor::Names(_))),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() { "no command waits".into() } else { format!("waiting: {}", parts.join(", ")) }
    }

    pub fn tick(&self) {
        self.progress.fetch_add(1, Ordering::Relaxed);
    }

    pub fn halted(&self) -> bool {
        self.halt.load(Ordering::Relaxed)
    }

    pub fn lookup(&self, name: &str) -> Option<String> {
        self.captures.read().unwrap().get(name).cloned()
    }

    /// `"$name"` becomes the captured id; any other string stays.
    pub fn resolve_str(&self, s: &str) -> Result<String, String> {
        match s.strip_prefix('$') {
            Some(name) => self.lookup(name).ok_or_else(|| name.to_string()),
            None => Ok(s.to_string()),
        }
    }

    pub fn resolve_value(&self, v: &Value) -> Result<Value, String> {
        Ok(match v {
            Value::String(s) => Value::String(self.resolve_str(s)?),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.resolve_value(x)).collect::<Result<_, _>>()?),
            Value::Object(o) => {
                let mut m = serde_json::Map::new();
                for (k, x) in o {
                    m.insert(k.clone(), self.resolve_value(x)?);
                }
                Value::Object(m)
            }
            other => other.clone(),
        })
    }

    /// Replaces every `$name` token in a path (names are letters, digits, `-` and `_`).
    pub fn resolve_path(&self, p: &str) -> Result<String, String> {
        let mut out = String::with_capacity(p.len());
        let mut chars = p.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '$' {
                out.push(c);
                continue;
            }
            let mut name = String::new();
            while let Some(&n) = chars.peek() {
                if n.is_ascii_alphanumeric() || n == '-' || n == '_' {
                    name.push(n);
                    chars.next();
                } else {
                    break;
                }
            }
            out.push_str(&self.lookup(&name).ok_or(name)?);
        }
        Ok(out)
    }

    pub async fn get(&self, path: &str) -> Result<Answer> {
        let r = self.client.get(format!("{}/{}", self.base, path)).send().await?;
        let status = r.status().as_u16();
        let raw = r.text().await?;
        Ok(Answer { status, body: serde_json::from_str(&raw).unwrap_or(Value::Null), raw })
    }

    pub async fn post(&self, path: &str, body: &str, signature: Option<(&str, bool)>) -> Result<Answer> {
        let mut req = self.client.post(format!("{}/{}", self.base, path)).header("content-type", "application/json").body(body.to_string());
        if let Some((header, valid)) = signature {
            let sig = if valid { hmac_hex(self.secret.as_bytes(), body.as_bytes()) } else { hmac_hex(b"not-the-secret", body.as_bytes()) };
            req = req.header(header, sig);
        }
        let r = req.send().await?;
        let status = r.status().as_u16();
        let raw = r.text().await?;
        Ok(Answer { status, body: serde_json::from_str(&raw).unwrap_or(Value::Null), raw })
    }

    /// Every row of a list query, page by page. Returns (rows, total of the first page).
    pub async fn scan(&self, query: &str, page_size: u32) -> Result<(Vec<Value>, Option<u64>)> {
        let sep = if query.contains('?') { '&' } else { '?' };
        let mut rows = Vec::new();
        let mut total = None;
        for page in 1.. {
            let a = self.get(&format!("{query}{sep}page={page}&pageSize={page_size}")).await?;
            if a.status != 200 {
                return Err(anyhow!("{query} page {page}: status {} {}", a.status, a.raw.chars().take(200).collect::<String>()));
            }
            if total.is_none() {
                total = a.body.get("total").and_then(Value::as_u64);
            }
            let items = items(&a.body);
            let n = items.len();
            rows.extend(items);
            if n < page_size as usize || total.is_some_and(|t| rows.len() as u64 >= t) || page > 100_000 {
                break;
            }
        }
        Ok((rows, total))
    }
}

/// The rows of an answer: the `items` of the envelope, or a bare array, with keys in camelCase.
pub fn items(body: &Value) -> Vec<Value> {
    let rows = match body {
        Value::Object(o) => o.get("items").and_then(Value::as_array).cloned().unwrap_or_default(),
        Value::Array(a) => a.clone(),
        _ => vec![],
    };
    rows.iter().map(camel_keys).collect()
}

/// snake_case keys become camelCase, as the C4 normalization does: both are the same contract.
pub fn camel_keys(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (camel(k), camel_keys(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(camel_keys).collect()),
        other => other.clone(),
    }
}

fn camel(k: &str) -> String {
    let mut out = String::with_capacity(k.len());
    let mut up = false;
    for c in k.chars() {
        if c == '_' && !out.is_empty() {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

pub fn hmac_hex(key: &[u8], msg: &[u8]) -> String {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let d = Sha256::digest(key);
        k[..32].copy_from_slice(&d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(msg);
    let ih = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(ih);
    outer.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Every `$name` a body refers to.
pub fn refs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => {
            if let Some(n) = s.strip_prefix('$') {
                out.push(n.to_string());
            }
        }
        Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
        Value::Object(o) => o.values().for_each(|x| refs(x, out)),
        _ => {}
    }
}

/// Every `$name` token in a path.
pub fn path_refs(p: &str) -> Vec<String> {
    p.split('$').skip(1).map(|t| t.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect::<String>()).filter(|n| !n.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_find_every_placeholder_and_a_known_capture_never_dies() {
        let mut out = Vec::new();
        refs(&serde_json::json!({"id": "$copy-1", "x": ["$reader-2", "plain"]}), &mut out);
        assert_eq!(out, vec!["copy-1", "reader-2"]);
        assert_eq!(path_refs("c/list?copyId=$copy-1&r=$reader-2"), vec!["copy-1", "reader-2"]);
        let api = Api::new("http://x", "s", 1).unwrap();
        api.capture("a", "1");
        api.kill("a");
        api.kill("b");
        assert!(!api.is_dead("a"));
        assert!(api.is_dead("b"));
    }

    #[test]
    fn a_capture_keeps_its_first_value_and_counts_a_different_later_one() {
        let api = Api::new("http://x", "s", 1).unwrap();
        api.capture("copy-1", "policy");
        api.capture("copy-1", "policy");
        assert_eq!(api.clash_count(), 0, "the same value again is no clash");
        api.capture("copy-1", "extra");
        assert_eq!(api.lookup("copy-1").as_deref(), Some("policy"));
        assert_eq!(api.clash_count(), 1);
        assert_eq!(api.clash_at(0), Some(Clash { capture: "copy-1".into(), kept: "policy".into(), later: "extra".into() }));
        assert_eq!(api.clash_at(1), None);
    }

    #[test]
    fn hmac_matches_rfc4231_case_2() {
        assert_eq!(hmac_hex(b"Jefe", b"what do ya want for nothing?"), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn snake_keys_become_camel() {
        let rows = items(&serde_json::json!({"items": [{"branch_codes": ["1"], "listed_on": "x", "id": "a"}], "total": 1}));
        assert_eq!(rows[0], serde_json::json!({"branchCodes": ["1"], "listedOn": "x", "id": "a"}));
    }

    #[test]
    fn path_placeholders_resolve() {
        let api = Api::new("http://x", "s", 1).unwrap();
        api.capture("task-5", "01ABC");
        assert_eq!(api.resolve_path("tasks/get-task?id=$task-5&x=1").unwrap(), "tasks/get-task?id=01ABC&x=1");
        assert_eq!(api.resolve_path("q?id=$nope"), Err("nope".to_string()));
    }
}
