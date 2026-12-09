//! One timed run of one app on one target: boot, write, catch-up, timers and outbound, verify,
//! read, tear down.

use crate::client::{Api, Clash, WaitFor};
use crate::config::Config;
use crate::machine::{self, Machine};
use crate::mock;
use crate::stack::{self, Source, Stack};
use crate::stats::{summarize, Lat};
use crate::verify::{self, CheckResult};
use crate::workload::{Cmd, Track, Workload};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Semaphore};

#[derive(Debug, Clone)]
pub struct RunOpts {
    pub app: String,
    pub target: String,
    pub repeat: u32,
    /// Repeats the matrix plans for this app and target (1 for a single run).
    pub repeats_planned: u32,
    pub source: Source,
    pub write_concurrency: usize,
    pub read_concurrency: usize,
    pub allow_noisy: bool,
    pub keep: bool,
    pub mock_fail_first: f64,
    /// Percent of mixed-phase operations that are reads; 0 skips the phase.
    pub mix_read_pct: u32,
    pub mixed_concurrency: usize,
    pub mixed_ops: Option<u64>,
    pub catchup_timeout: Duration,
    pub resolve_timeout: Duration,
    pub boot_timeout: Duration,
    /// Names the stack dir and compose project, so a run on other ports never shares one.
    pub stack_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Unexpected {
    pub seq: u64,
    pub kind: String,
    pub expect: u16,
    pub got: u16,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WritePhase {
    pub commands: u64,
    pub wall_s: f64,
    pub per_s: f64,
    pub latency: Lat,
    pub by_kind: BTreeMap<String, Lat>,
    pub status_counts: BTreeMap<String, u64>,
    pub ok: u64,
    pub expected_refusals: u64,
    pub unexpected: u64,
    pub errors: u64,
    /// Commands without an answer within the limit: the app may have done them all the same.
    #[serde(default)]
    pub unanswered: u64,
    /// Commands not sent because they build on one without an answer.
    #[serde(default)]
    pub skipped_behind_unanswered: u64,
    pub awaits: u64,
    pub await_wait: Lat,
    pub await_timeouts: u64,
    /// Repeats after a CONCURRENCY_CONFLICT answer, as a real client retries an optimistic-lock loss.
    #[serde(default)]
    pub conflict_retries: u64,
    pub samples: Vec<Unexpected>,
    /// Commands skipped at once because a capture they need can never arrive.
    #[serde(default)]
    pub skipped_dead_capture: u64,
    #[serde(default)]
    pub lost_captures: u64,
    /// The first captures lost, with the answer of the last command that named their source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture_losses: Vec<CaptureLoss>,
    /// Matches that named a different row for a capture already set: an ambiguous await or duplicate rows.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub capture_clashes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CaptureLoss {
    pub capture: String,
    pub seq: u64,
    pub kind: String,
    pub cause: String,
    /// E.g. the check-out whose loan never showed: its status and body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_answer: Option<Unexpected>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReadPhase {
    pub queries: u64,
    pub wall_s: f64,
    pub per_s: f64,
    pub latency: Lat,
    pub by_kind: BTreeMap<String, Lat>,
    pub unexpected: u64,
    pub errors: u64,
    pub skipped: u64,
    pub samples: Vec<Unexpected>,
    /// Why the phase was stopped before its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled: Option<String>,
}

/// Reads and writes at once, like a site in use: each side measured under the other's load.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MixedPhase {
    pub mix: String,
    pub concurrency: usize,
    pub wall_s: f64,
    pub reads: u64,
    pub read_per_s: f64,
    pub read_latency: Lat,
    pub read_by_kind: BTreeMap<String, Lat>,
    pub read_unexpected: u64,
    pub read_errors: u64,
    pub writes: u64,
    pub write_per_s: f64,
    pub write_latency: Lat,
    pub write_unexpected: u64,
    pub write_errors: u64,
    #[serde(default)]
    pub write_unanswered: u64,
    #[serde(default)]
    pub skipped_behind_unanswered: u64,
    pub await_timeouts: u64,
    /// From a write's answer until a read shows it (sampled).
    pub freshness: Lag,
    pub samples: Vec<Unexpected>,
    #[serde(default)]
    pub skipped_dead_capture: u64,
    #[serde(default)]
    pub lost_captures: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture_losses: Vec<CaptureLoss>,
    /// Matches that named a different row for a capture already set: an ambiguous await or duplicate rows.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub capture_clashes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled: Option<String>,
}

/// Between the write and the mixed phase: how long the read side takes to apply what the write
/// phase left behind, timed on marker writes the app's probes can see.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Drain {
    /// `markers` (probed writes), `totals` (the expected end state, when no mixed phase follows) or `none`.
    pub method: String,
    /// From the write phase's last answer until every marker shows on the read side (s).
    pub drain_s: Option<f64>,
    /// Accepted write-phase commands the read side had not applied when the write phase ended.
    pub backlog: Option<u64>,
    /// Backlog over drain time: accepted writes the read side applied per second while draining.
    pub projection_per_s: Option<f64>,
    pub accepted: u64,
    pub markers: u64,
    pub markers_seen: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Lag {
    pub tracked: u64,
    pub observed: u64,
    pub lag: Lat,
    /// Timers: from the command's answer until the due moment (the loan first showing, for a past date).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_after_answer: Option<Lat>,
    /// Timers the observer's poll missed and only a gated await saw.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub seen_by_await_only: u64,
    /// Freshness: writes not probed, as a later accepted write of their key may hide the effect.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub superseded: u64,
    /// Freshness: the first probes not seen in time, as `#seq kind`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missed: Vec<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RunResult {
    pub app: String,
    pub target: String,
    pub repeat: u32,
    /// Repeats planned for this app and target when the run started; 0 in results older than the field.
    #[serde(default)]
    pub repeats_planned: u32,
    pub source: String,
    pub started: String,
    pub workload: crate::workload::Meta,
    pub write_concurrency: usize,
    pub read_concurrency: usize,
    pub noisy: bool,
    /// `--stores-in-memory`: the speeds of this run do not compare with those of others.
    #[serde(default)]
    pub stores_in_memory: bool,
    /// On battery, or the power state changed during the run: the speeds do not compare with those of others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub power_warnings: Vec<String>,
    pub machine_before: Machine,
    pub machine_after: Machine,
    pub build_s: f64,
    pub boot_s: f64,
    /// The app services and their `APP_ROLE`, e.g. `api(api) + worker(worker)`; empty in older results.
    #[serde(default)]
    pub process_shape: String,
    /// From the api's readiness until the worker ran its feeds (`ops status --alive`); the timed
    /// phases start only then. None without a worker service or a repair CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_alive_s: Option<f64>,
    pub write: WritePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain: Option<Drain>,
    pub catchup_s: Option<f64>,
    pub verified_after_s: Option<f64>,
    pub timers: Option<Lag>,
    pub outbound: Option<Lag>,
    pub mock: BTreeMap<String, mock::MockSummary>,
    #[serde(default)]
    pub mixed: Option<MixedPhase>,
    pub read: ReadPhase,
    pub verify: Vec<CheckResult>,
    pub verify_pass: bool,
    pub error: Option<String>,
    /// Known generator issues for this app and target (from bench.yaml).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl RunResult {
    /// Everything this run checked and found wrong, one line each; empty for a run that passed.
    pub fn failures(&self) -> Vec<String> {
        let mut out: Vec<String> = self.error.iter().map(|e| e.lines().next().unwrap_or("").to_string()).collect();
        out.extend(self.verify.iter().filter(|c| !c.pass).map(|c| format!("{}: {}", c.name, c.detail)));
        let m = self.mixed.clone().unwrap_or_default();
        for (what, n) in [
            ("commands answered with another status than the workload expects", self.write.unexpected + m.write_unexpected),
            ("commands whose request failed", self.write.errors + m.write_errors),
            ("waits for the read side that ran out of time", self.write.await_timeouts + m.await_timeouts),
            ("queries answered with another status than the workload expects", self.read.unexpected + m.read_unexpected),
            ("queries without an answer", self.read.errors + m.read_errors),
        ] {
            if n > 0 {
                out.push(format!("{n} {what}"));
            }
        }
        let unanswered = self.write.unanswered + m.write_unanswered;
        if unanswered > 0 {
            let behind = self.write.skipped_behind_unanswered + m.skipped_behind_unanswered;
            out.push(format!("{unanswered} commands without an answer within {} s, so it is unknown whether the app did them; {behind} commands that build on them were not sent", crate::client::ANSWER_LIMIT.as_secs()));
        }
        if out.is_empty() && !self.verify_pass {
            out.push("the end state was not checked".into());
        }
        out
    }

    /// As for `conform`: 0 passed, 1 a check failed, 2 the stack could not be built or booted.
    pub fn exit_code(&self) -> i32 {
        match (self.boot_s > 0.0, self.failures().is_empty()) {
            (false, _) => 2,
            (_, false) => 1,
            _ => 0,
        }
    }
}

struct Rec {
    kind: String,
    us: u64,
    ack: Instant,
}

/// A 2xx answer with what a probe needs to find its effect on the read side.
struct Accepted {
    seq: u64,
    key: String,
    kind: String,
    ack: Instant,
    id: Option<String>,
    body: Value,
}

#[derive(Default)]
struct Shared {
    recs: Vec<Rec>,
    accepted: Vec<Accepted>,
    status_counts: BTreeMap<String, u64>,
    ok: u64,
    refused: u64,
    unexpected: u64,
    errors: u64,
    unanswered: u64,
    skipped_behind_unanswered: u64,
    awaits: u64,
    await_us: Vec<u64>,
    await_timeouts: u64,
    conflict_retries: u64,
    samples: Vec<Unexpected>,
    timer_due: Vec<(String, Instant)>,
    /// When each timer's row first showed (its due moment for a timer due at once).
    timer_visible: Vec<(String, Instant)>,
    /// When a gated command's await saw a timer's effect: a sighting the next step cannot erase.
    timer_witnessed: Vec<(String, Instant)>,
    outbound_acks: Vec<(String, Instant)>,
    skipped_dead: u64,
    lost: u64,
    losses: Vec<CaptureLoss>,
    /// The last answer of a command whose body named each capture.
    last_by_ref: HashMap<String, Unexpected>,
}

const MAX_LOSS_RECORDS: usize = 20;

/// Read latencies per query kind, unexpected statuses, errors and samples.
type ReadTally = Arc<Mutex<(BTreeMap<String, Vec<u64>>, u64, u64, Vec<Unexpected>)>>;

fn own_names(cmd: &Cmd) -> impl Iterator<Item = &str> {
    cmd.resolve.iter().filter_map(|r| r.capture.as_deref()).chain(cmd.capture.as_deref()).chain(cmd.mark.as_deref())
}

impl Shared {
    /// A command is not sent because `dead` never comes.
    fn skip(&mut self, api: &Api, cmd: &Cmd, dead: &str) {
        self.skipped_dead += 1;
        if api.is_unanswered_name(dead) {
            self.skipped_behind_unanswered += 1;
            own_names(cmd).for_each(|n| api.mark_unanswered(n));
        }
    }

    /// Notes that `capture` can never arrive; the source answer is the last one naming `source`.
    fn lose(&mut self, api: &Api, capture: Option<&str>, cmd: &Cmd, cause: String, source: &[String]) {
        let Some(c) = capture else { return };
        if api.lookup(c).is_some() || api.is_dead(c) {
            return;
        }
        api.kill(c);
        self.lost += 1;
        if self.losses.len() < MAX_LOSS_RECORDS {
            let source_answer = source.iter().find_map(|n| self.last_by_ref.get(n)).cloned();
            self.losses.push(CaptureLoss { capture: c.to_string(), seq: cmd.seq, kind: cmd.kind.clone(), cause, source_answer });
        }
    }
}

/// Before every build or boot: enough disk, and the resource check's verdict obeyed.
/// Before the image build: enough disk, and no stalling box. A busy box builds niced; the build
/// is not a timed phase that counts, so it never marks the run noisy.
pub async fn preflight() -> Result<bool> {
    let free = machine::disk_free_gb();
    if free < machine::MIN_FREE_GB {
        bail!("only {free} GB free on /, need {} GB before a Docker build", machine::MIN_FREE_GB);
    }
    loop {
        let (verdict, reasons) = machine::resource_check();
        match verdict.as_str() {
            "GO" => return Ok(false),
            "WAIT" => {
                eprintln!("  resource check WAIT ({reasons}): waiting 30 s before the build");
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            _ => return Ok(true),
        }
    }
}

/// After the build, before the timed phases: waits for GO (own builds and containers not
/// counted). With `allow_noisy` it goes ahead and marks the run noisy instead.
pub async fn gate(project: &str, allow_noisy: bool) -> (String, bool) {
    let start = Instant::now();
    let mut said_stalled = false;
    let mut last_note = Instant::now() - Duration::from_secs(120);
    loop {
        let (verdict, reasons) = machine::gate_verdict(project);
        if verdict == "GO" {
            return (verdict, false);
        }
        if allow_noisy {
            eprintln!("  gate {verdict} ({reasons}): timed phases run anyway, marked noisy");
            return (verdict, true);
        }
        if last_note.elapsed() >= Duration::from_secs(60) {
            eprintln!("  gate {verdict} ({reasons}): waiting for GO, {} s so far", start.elapsed().as_secs());
            last_note = Instant::now();
        }
        if !said_stalled && start.elapsed() >= Duration::from_secs(900) {
            println!("GATE-STALLED {project}: not GO for 15 min ({verdict}: {reasons})");
            said_stalled = true;
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

#[derive(Debug, PartialEq)]
enum Miss {
    Timeout(String),
    /// A capture the await needs can never arrive.
    Dead(String),
    Halted,
}

/// The first capture `names` needs that is known to be lost.
fn first_dead(api: &Api, names: &[String]) -> Option<String> {
    names.iter().find(|n| api.lookup(n).is_none() && api.is_dead(n)).cloned()
}

fn resolve_refs(r: &crate::workload::Resolve) -> Vec<String> {
    let mut names = crate::client::path_refs(&r.query);
    names.extend(r.match_value.strip_prefix('$').map(String::from));
    names.extend(r.where_eq.values().filter_map(|v| v.strip_prefix('$').map(String::from)));
    names
}

async fn resolve(api: &Api, r: &crate::workload::Resolve, timeout: Duration, polls: &Semaphore) -> Result<Duration, Miss> {
    resolve_every(api, r, timeout, polls, Duration::from_millis(300)).await
}

async fn resolve_every(api: &Api, r: &crate::workload::Resolve, timeout: Duration, polls: &Semaphore, every: Duration) -> Result<Duration, Miss> {
    let start = Instant::now();
    let names = resolve_refs(r);
    loop {
        if api.halted() {
            return Err(Miss::Halted);
        }
        if let Some(d) = first_dead(api, &names) {
            return Err(Miss::Dead(d));
        }
        if start.elapsed() > timeout {
            return Err(Miss::Timeout(format!("no row with {}={} in {} within {}s", r.match_field, r.match_value, r.query, timeout.as_secs())));
        }
        if let Some(c) = &r.capture {
            if api.lookup(c).is_some() {
                return Ok(start.elapsed());
            }
        }
        let (Ok(q), Ok(want)) = (api.resolve_path(&r.query), api.resolve_str(&r.match_value)) else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let wheres: Option<Vec<(String, String)>> = r.where_eq.iter().map(|(k, v)| api.resolve_str(v).ok().map(|v| (k.clone(), v))).collect();
        let Some(wheres) = wheres else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let scanned = {
            let _poll = polls.acquire().await.unwrap();
            if r.capture.as_ref().is_some_and(|c| api.lookup(c).is_some()) {
                continue;
            }
            api.scan(&q, r.page_size).await
        };
        if let Ok((rows, _)) = scanned {
            let s = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
            if let Some(row) = rows.iter().find(|row| s(row.get(&r.match_field)).as_deref() == Some(want.as_str()) && wheres.iter().all(|(k, v)| s(row.get(k)).as_deref() == Some(v.as_str()))) {
                if let Some(c) = &r.capture {
                    if let Some(id) = s(row.get(&r.field)) {
                        api.capture(c, &id);
                    }
                }
                api.tick();
                return Ok(start.elapsed());
            }
        }
        tokio::time::sleep(every).await;
    }
}

/// A timer id with its placeholders filled, e.g. `$copy-1|$reader-2`.
fn timer_key(api: &Api, id: &str) -> Option<String> {
    id.split('|').map(|p| api.resolve_str(p)).collect::<Result<Vec<_>, _>>().ok().map(|p| p.join("|"))
}

const MAX_CONFLICT_RETRIES: u64 = 5;

fn is_conflict(a: &crate::client::Answer) -> bool {
    a.status == 409 && a.body.pointer("/details/errorCode").and_then(Value::as_str) == Some("CONCURRENCY_CONFLICT")
}

/// Waits until every name is captured. No time limit of its own: what sets a name may be far back in
/// the queue, and it either arrives or is lost. The stall guard and the phase cap end a phase that hangs.
async fn await_names(api: &Api, names: &[String]) -> Result<(), Miss> {
    loop {
        if api.halted() {
            return Err(Miss::Halted);
        }
        if let Some(d) = first_dead(api, names) {
            return Err(Miss::Dead(d));
        }
        if names.iter().all(|n| api.lookup(n).is_some()) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Only the POST holds a write permit: a command waiting on its key or on the read side holds
/// none, so waits can never starve the commands they wait for.
/// What a sent command answered: status, the id in the answer, the request body as sent, when.
struct Sent {
    status: u16,
    id: Option<String>,
    body: Value,
    ack: Instant,
}

async fn send(api: Arc<Api>, cmd: Cmd, sh: Arc<Mutex<Shared>>, resolve_timeout: Duration, writes: Arc<Semaphore>, polls: Arc<Semaphore>) -> Option<Sent> {
    let sent = attempt(api.clone(), &cmd, sh.clone(), resolve_timeout, writes, polls).await;
    api.waits_no_more(cmd.seq);
    // Whoever waits for a name must learn that it never comes: no path out of a command leaves one open.
    if !api.halted() {
        let mut s = sh.lock().unwrap();
        for name in cmd.resolve.iter().filter_map(|r| r.capture.as_deref()).chain(cmd.capture.as_deref()) {
            s.lose(&api, Some(name), &cmd, format!("{} did not name it", cmd.kind), &[]);
        }
        if let Some(m) = &cmd.mark {
            api.kill(m);
        }
    }
    sent
}

async fn attempt(api: Arc<Api>, cmd: &Cmd, sh: Arc<Mutex<Shared>>, resolve_timeout: Duration, writes: Arc<Semaphore>, polls: Arc<Semaphore>) -> Option<Sent> {
    let mut inputs = cmd.after.clone();
    inputs.extend(cmd.resolve.iter().flat_map(resolve_refs));
    // The body's names too, except the one this command's own wait captures: nothing waits for a lost step.
    let own = cmd.resolve.as_ref().and_then(|r| r.capture.clone());
    let mut body_names = Vec::new();
    crate::client::refs(&cmd.body, &mut body_names);
    inputs.extend(body_names.into_iter().filter(|n| Some(n) != own.as_ref()));
    api.waits_for(cmd.seq, &cmd.kind, WaitFor::Names(inputs.clone()));
    let ready = await_names(&api, &inputs).await;
    if let Err(Miss::Dead(d)) = &ready {
        let mut s = sh.lock().unwrap();
        s.skip(&api, cmd, d);
        for name in cmd.resolve.iter().filter_map(|r| r.capture.as_deref()).chain(cmd.capture.as_deref()) {
            s.lose(&api, Some(name), cmd, format!("needs {d}, which was lost"), &inputs);
        }
    }
    ready.ok()?;
    if let Some(r) = &cmd.resolve {
        api.waits_for(cmd.seq, &cmd.kind, WaitFor::Row(format!("{}={} in {}", r.match_field, r.match_value, r.query)));
        match resolve(&api, r, resolve_timeout, &polls).await {
            Ok(d) => {
                let mut s = sh.lock().unwrap();
                s.awaits += 1;
                s.await_us.push(d.as_micros() as u64);
                if let Some(id) = r.witness.as_deref().and_then(|w| timer_key(&api, w)) {
                    s.timer_witnessed.push((id, Instant::now()));
                }
            }
            Err(miss) => {
                let mut s = sh.lock().unwrap();
                let names = resolve_refs(r);
                let cause = match &miss {
                    Miss::Timeout(e) => {
                        s.await_timeouts += 1;
                        if s.samples.len() < 20 {
                            s.samples.push(Unexpected { seq: cmd.seq, kind: cmd.kind.clone(), expect: cmd.expect, got: 0, body: e.clone() });
                        }
                        e.clone()
                    }
                    Miss::Dead(d) => {
                        s.skip(&api, cmd, d);
                        format!("needs {d}, which was lost")
                    }
                    Miss::Halted => "stopped by the stall guard".to_string(),
                };
                if miss != Miss::Halted {
                    s.lose(&api, r.capture.as_deref(), cmd, cause.clone(), &names);
                    s.lose(&api, cmd.capture.as_deref(), cmd, cause, &names);
                }
                return None;
            }
        }
    }
    if cmd.path.is_empty() {
        cmd.mark.iter().for_each(|m| api.capture(m, "done"));
        return None; // a pure wait
    }
    // A body naming an id another key captures waits for that capture, like a real caller would.
    let mut names = Vec::new();
    crate::client::refs(&cmd.body, &mut names);
    if let Err(miss) = await_names(&api, &names).await {
        if let Miss::Dead(missing) = miss {
            let mut s = sh.lock().unwrap();
            s.skip(&api, cmd, &missing);
            s.lose(&api, cmd.capture.as_deref(), cmd, format!("needs {missing}, which was lost"), &names);
        }
        return None;
    }
    let sent_body = api.resolve_value(&cmd.body).expect("every name of the body is captured");
    let body = sent_body.to_string();
    let sig = cmd.sign.as_ref().map(|s| (s.header.as_str(), s.valid));
    api.waits_no_more(cmd.seq);
    let permit = writes.acquire_owned().await.unwrap();
    if api.halted() {
        return None;
    }
    api.waits_for(cmd.seq, &cmd.kind, WaitFor::Answer);
    let t0 = Instant::now();
    let mut answer = api.post(&cmd.path, &body, sig).await;
    for attempt in 1..=MAX_CONFLICT_RETRIES {
        if !matches!(&answer, Ok(a) if is_conflict(a)) {
            break;
        }
        sh.lock().unwrap().conflict_retries += 1;
        tokio::time::sleep(Duration::from_millis(20 * attempt)).await;
        answer = api.post(&cmd.path, &body, sig).await;
    }
    let us = t0.elapsed().as_micros() as u64;
    drop(permit);
    let ack = Instant::now();
    let unanswered = answer.as_ref().is_err_and(crate::client::is_unanswered);
    if answer.is_ok() {
        api.tick();
    }
    let mut s = sh.lock().unwrap();
    if unanswered {
        own_names(cmd).for_each(|n| api.mark_unanswered(n));
    }
    let seen = Unexpected {
        seq: cmd.seq,
        kind: cmd.kind.clone(),
        expect: cmd.expect,
        got: answer.as_ref().map_or(0, |a| a.status),
        body: match &answer {
            Ok(a) => a.raw.chars().take(300).collect(),
            Err(e) if unanswered => format!("no answer within the limit, the app may have done it: {e}"),
            Err(e) => e.to_string(),
        },
    };
    for n in &names {
        s.last_by_ref.insert(n.clone(), seen.clone());
    }
    if !matches!(&answer, Ok(a) if (200..300).contains(&a.status)) {
        s.lose(&api, cmd.capture.as_deref(), cmd, if answer.is_ok() { format!("{} answered {}", cmd.kind, seen.got) } else { format!("{}: {}", cmd.kind, seen.body) }, &[]);
    }
    match answer {
        Err(_) => {
            if unanswered {
                s.unanswered += 1;
            } else {
                s.errors += 1;
            }
            if s.samples.len() < 20 {
                s.samples.push(seen);
            }
        }
        Ok(a) => {
            *s.status_counts.entry(a.status.to_string()).or_insert(0) += 1;
            if a.status == cmd.expect {
                cmd.mark.iter().for_each(|m| api.capture(m, "done"));
                if a.status >= 400 {
                    s.refused += 1;
                } else {
                    s.ok += 1;
                }
            } else {
                s.unexpected += 1;
                if s.samples.len() < 20 {
                    s.samples.push(Unexpected { seq: cmd.seq, kind: cmd.kind.clone(), expect: cmd.expect, got: a.status, body: a.raw.chars().take(300).collect() });
                }
            }
            if (200..300).contains(&a.status) {
                if let (Some(c), Some(id)) = (&cmd.capture, a.body.get("id").and_then(Value::as_str)) {
                    api.capture(c, id);
                }
                match &cmd.track {
                    Some(Track::Timer { id, after_ms, due }) => {
                        if let Some(id) = timer_key(&api, id) {
                            s.timer_due.push((id.clone(), ack + Duration::from_millis(*after_ms)));
                            if let Some(due) = due.clone() {
                                let (api, sh, polls) = (api.clone(), sh.clone(), polls.clone());
                                tokio::spawn(async move {
                                    if resolve_every(&api, &due, resolve_timeout, &polls, Duration::from_millis(50)).await.is_ok() {
                                        sh.lock().unwrap().timer_visible.push((id, Instant::now()));
                                    }
                                });
                            }
                        }
                    }
                    Some(Track::Outbound { token, .. }) => s.outbound_acks.push((token.clone(), ack)),
                    None => {}
                }
                let id = a.body.get("id").and_then(Value::as_str).map(String::from);
                s.accepted.push(Accepted { seq: cmd.seq, key: cmd.key.clone(), kind: cmd.kind.clone(), ack, id, body: sent_body.clone() });
            }
            s.recs.push(Rec { kind: cmd.kind.clone(), us, ack });
            return Some(Sent { status: a.status, id: a.body.get("id").and_then(Value::as_str).map(String::from), body: sent_body, ack });
        }
    }
    None
}

/// When the probe's read showed the row: the moment that page answered. A scan reads the
/// last page first, where a list in insertion order holds the newest rows.
async fn probe_seen(api: &Api, f: &crate::workload::Filled, scan: Option<u32>) -> Option<Instant> {
    let page = |n: u64| {
        let size = scan.unwrap_or(0);
        let sep = if f.query.contains('?') { '&' } else { '?' };
        format!("{}{sep}pageSize={size}&page={n}", f.query)
    };
    let first = api.get(&if scan.is_some() { page(1) } else { f.query.clone() }).await.ok()?;
    let at = Instant::now();
    if f.hit(&crate::client::items(&first.body)) {
        return Some(at);
    }
    let size = scan?;
    let total = first.body.get("total").and_then(Value::as_u64).unwrap_or(0);
    for n in (2..=total.div_ceil(u64::from(size))).rev() {
        let a = api.get(&page(n)).await.ok()?;
        if f.hit(&crate::client::items(&a.body)) {
            return Some(Instant::now());
        }
    }
    None
}

/// The latest moment any operation finished.
#[derive(Default)]
struct LastEnd(Mutex<Option<Instant>>);

impl LastEnd {
    fn mark(&self) {
        let now = Instant::now();
        let mut l = self.0.lock().unwrap();
        *l = Some(l.map_or(now, |t| t.max(now)));
    }

    fn wall(&self, start: Instant) -> Duration {
        self.0.lock().unwrap().map_or(Duration::ZERO, |t| t.saturating_duration_since(start))
    }
}

/// Splits off the last `writes` real commands (with the waits between them) for the mixed phase.
/// The head keeps everything before, so each key's order holds across the two phases.
fn split_tail(cmds: &[Cmd], writes: usize) -> (&[Cmd], &[Cmd]) {
    if writes == 0 {
        return (cmds, &[]);
    }
    let mut seen = 0;
    let mut cut = cmds.len();
    for (i, c) in cmds.iter().enumerate().rev() {
        if !c.path.is_empty() {
            seen += 1;
        }
        cut = i;
        if seen == writes {
            break;
        }
    }
    cmds.split_at(cut)
}

/// Probes tracked, lags seen (us), probes missed.
type Fresh = (u64, Vec<u64>, Vec<String>);

/// Each key's last write expected to be accepted: only its effect is sure to stay visible.
fn last_accepted_per_key(cmds: &[Cmd]) -> HashMap<&str, u64> {
    cmds.iter().filter(|c| !c.path.is_empty() && (200..300).contains(&c.expect)).map(|c| (c.key.as_str(), c.seq)).collect()
}

fn superseded_in(cmd: &Cmd, last_ok: &HashMap<&str, u64>) -> bool {
    !cmd.path.is_empty() && (200..300).contains(&cmd.expect) && last_ok.get(cmd.key.as_str()) != Some(&cmd.seq)
}

/// Reads and writes interleaved on a fixed seed at one total concurrency. Writes keep their
/// key order; a sample of creates is probed until a read shows it (freshness).
async fn mixed_phase(api: Arc<Api>, tail: &[Cmd], w: &Workload, reads: u64, o: &RunOpts, probes: &[crate::workload::Probe]) -> (MixedPhase, Arc<Mutex<Shared>>, Option<Instant>) {
    let clashes_before = api.clash_count();
    let writes_n = tail.iter().filter(|c| !c.path.is_empty()).count();
    let mut rng = crate::prng::Rng::new(w.meta.seed).fork("mixed");
    let mut plan: Vec<bool> = std::iter::repeat_n(true, reads as usize).chain(std::iter::repeat_n(false, writes_n)).collect();
    for i in (1..plan.len()).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        plan.swap(i, j);
    }
    let sh = Arc::new(Mutex::new(Shared::default()));
    let slots = Arc::new(Semaphore::new(o.mixed_concurrency));
    let polls = Arc::new(Semaphore::new(o.mixed_concurrency));
    let probe_slots = Arc::new(Semaphore::new(4));
    let reads_out: ReadTally = Arc::new(Mutex::new(Default::default()));
    let fresh: Arc<Mutex<Fresh>> = Arc::new(Mutex::new((0, Vec::new(), Vec::new())));
    let last_ok = last_accepted_per_key(tail);
    let mut superseded = 0u64;
    let mut last: HashMap<String, oneshot::Receiver<()>> = HashMap::new();
    let mut handles = Vec::new();
    let mut ti = 0;
    let mut probed = 0usize;
    let start = Instant::now();
    let ops_end = Arc::new(LastEnd::default());
    let cap = phase_cap(MIXED_CAP_AT_QUARTER, w.meta.scale);
    let guard = spawn_stall_guard(api.clone(), STALL_LIMIT, cap);
    let dispatch = |cmd: &Cmd, last: &mut HashMap<String, oneshot::Receiver<()>>, probe: Option<crate::workload::Probe>| {
        let prev = last.remove(&cmd.key);
        let (tx, rx) = oneshot::channel();
        last.insert(cmd.key.clone(), rx);
        let (api, sh, cmd, slots, polls, probe_slots, fresh, ops_end) = (api.clone(), sh.clone(), cmd.clone(), slots.clone(), polls.clone(), probe_slots.clone(), fresh.clone(), ops_end.clone());
        let timeout = o.resolve_timeout;
        let (seq, kind) = (cmd.seq, cmd.kind.clone());
        tokio::spawn(async move {
            if let Some(p) = prev {
                let _ = p.await;
            }
            let real = !cmd.path.is_empty();
            let sent = send(api.clone(), cmd, sh, timeout, slots, polls).await;
            if real {
                ops_end.mark();
            }
            let _ = tx.send(());
            if let (Some(p), Some(sent)) = (probe, sent) {
                if (200..300).contains(&sent.status) {
                    if let Some(f) = p.fill(sent.id.as_deref(), &sent.body) {
                        fresh.lock().unwrap().0 += 1;
                        let deadline = sent.ack + Duration::from_secs(30);
                        let mut seen_once = false;
                        while Instant::now() < deadline {
                            let seen = {
                                let _slot = probe_slots.acquire().await.unwrap();
                                probe_seen(&api, &f, p.scan).await
                            };
                            if let Some(at) = seen {
                                fresh.lock().unwrap().1.push(at.duration_since(sent.ack).as_micros() as u64);
                                seen_once = true;
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        let mut f = fresh.lock().unwrap();
                        if !seen_once && f.2.len() < 20 {
                            f.2.push(format!("#{seq} {kind}"));
                        }
                    }
                }
            }
        })
    };
    for (i, is_read) in plan.iter().enumerate() {
        if api.halted() {
            break;
        }
        if *is_read {
            let q = &w.queries[rng.below(w.queries.len() as u64) as usize];
            let Ok(path) = api.resolve_path(&q.path) else { continue };
            let permit = slots.clone().acquire_owned().await.unwrap();
            let (api, out, q, ops_end) = (api.clone(), reads_out.clone(), q.clone(), ops_end.clone());
            handles.push(tokio::spawn(async move {
                let t0 = Instant::now();
                let r = api.get(&path).await;
                let us = t0.elapsed().as_micros() as u64;
                if r.is_ok() {
                    api.tick();
                }
                ops_end.mark();
                drop(permit);
                let mut o = out.lock().unwrap();
                match r {
                    Ok(a) => {
                        o.0.entry(q.kind.clone()).or_default().push(us);
                        if a.status != q.expect {
                            o.1 += 1;
                            if o.3.len() < 20 {
                                o.3.push(Unexpected { seq: i as u64, kind: format!("{} {}", q.kind, path), expect: q.expect, got: a.status, body: a.raw.chars().take(300).collect() });
                            }
                        }
                    }
                    Err(e) => {
                        o.2 += 1;
                        if o.3.len() < 20 {
                            o.3.push(Unexpected { seq: i as u64, kind: q.kind.clone(), expect: q.expect, got: 0, body: e.to_string() });
                        }
                    }
                }
            }));
        } else {
            // The waits before the next real write go out with it.
            while ti < tail.len() {
                let cmd = &tail[ti];
                ti += 1;
                let mut probe = probes.iter().find(|p| p.kind == cmd.kind && probed < 200).copied();
                if probe.is_some() && superseded_in(cmd, &last_ok) {
                    superseded += 1;
                    probe = None;
                }
                if probe.is_some() {
                    probed += 1;
                }
                handles.push(dispatch(cmd, &mut last, probe));
                if !cmd.path.is_empty() {
                    break;
                }
            }
        }
    }
    while ti < tail.len() {
        handles.push(dispatch(&tail[ti], &mut last, None));
        ti += 1;
    }
    for h in handles {
        let _ = h.await;
    }
    guard.abort();
    // Throughput counts until the last read or write answered; probes still waiting do not count.
    let wall = ops_end.wall(start).as_secs_f64();
    let s = sh.lock().unwrap();
    let r = reads_out.lock().unwrap();
    let f = fresh.lock().unwrap();
    let read_all: Vec<u64> = r.0.values().flatten().copied().collect();
    let write_all: Vec<u64> = s.recs.iter().map(|x| x.us).collect();
    let last_ack = s.recs.iter().map(|x| x.ack).max();
    let m = MixedPhase {
        mix: format!("{}/{}", o.mix_read_pct, 100 - o.mix_read_pct),
        concurrency: o.mixed_concurrency,
        wall_s: round3(wall),
        reads: read_all.len() as u64,
        read_per_s: round3(read_all.len() as f64 / wall.max(1e-9)),
        read_latency: summarize(&read_all),
        read_by_kind: r.0.iter().map(|(k, v)| (k.clone(), summarize(v))).collect(),
        read_unexpected: r.1,
        read_errors: r.2,
        writes: write_all.len() as u64,
        write_per_s: round3(write_all.len() as f64 / wall.max(1e-9)),
        write_latency: summarize(&write_all),
        write_unexpected: s.unexpected,
        write_errors: s.errors,
        write_unanswered: s.unanswered,
        skipped_behind_unanswered: s.skipped_behind_unanswered,
        await_timeouts: s.await_timeouts,
        freshness: Lag { tracked: f.0, observed: f.1.len() as u64, lag: summarize(&f.1), superseded, missed: f.2.clone(), ..Default::default() },
        samples: s.samples.iter().chain(r.3.iter()).cloned().collect(),
        skipped_dead_capture: s.skipped_dead,
        lost_captures: s.lost,
        capture_losses: s.losses.clone(),
        capture_clashes: api.clash_count() - clashes_before,
        stalled: api.halted().then(|| halt_reason(&api, cap, wall, s.recs.len(), writes_n, s.skipped_dead, s.lost)),
    };
    drop(s);
    (m, sh, last_ack)
}

pub const STALL_LIMIT: Duration = Duration::from_secs(300);
/// Phase caps at scale 0.25, scaled linearly with the scale and never below `MIN_CAP`.
const WRITE_CAP_AT_QUARTER: Duration = Duration::from_secs(20 * 60);
const MIXED_CAP_AT_QUARTER: Duration = Duration::from_secs(10 * 60);
const MIN_CAP: Duration = Duration::from_secs(300);

fn phase_cap(at_quarter: Duration, scale: f64) -> Duration {
    at_quarter.mul_f64((scale / 0.25).max(0.0)).max(MIN_CAP)
}

/// How often a phase says what moved and what it waits for.
const SAY_EVERY: Duration = Duration::from_secs(60);

/// Halts every wait when no command answered and no await resolved for `limit`, or when the
/// phase has run for `cap`.
fn spawn_stall_guard(api: Arc<Api>, limit: Duration, cap: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let started = tokio::time::Instant::now();
        let mut seen = api.progress.load(Ordering::Relaxed);
        let mut since = started;
        let mut said = (seen, started);
        let halt = || {
            *api.stuck.lock().unwrap() = api.waiting_text();
            api.halt.store(true, Ordering::Relaxed);
        };
        loop {
            tokio::time::sleep(Duration::from_secs(5).min(limit).min(cap)).await;
            let now = api.progress.load(Ordering::Relaxed);
            if said.1.elapsed() >= SAY_EVERY {
                println!("    {} s: {} answers and fulfilled waits in the last {} s; {}", started.elapsed().as_secs(), now - said.0, said.1.elapsed().as_secs(), api.waiting_text());
                said = (now, tokio::time::Instant::now());
            }
            if started.elapsed() >= cap {
                api.capped.store(true, Ordering::Relaxed);
                halt();
                return;
            }
            if now != seen {
                (seen, since) = (now, tokio::time::Instant::now());
            } else if since.elapsed() >= limit {
                halt();
                return;
            }
        }
    })
}

/// Why a halted phase ended: too slow for its cap, or quiet for the stall limit.
fn halt_reason(api: &Api, cap: Duration, wall_s: f64, answered: usize, total: usize, skipped_dead: u64, lost: u64) -> String {
    let why = if api.capped.load(Ordering::Relaxed) {
        too_slow_reason(cap, wall_s, answered, total)
    } else {
        stall_reason(STALL_LIMIT, answered, total, skipped_dead, lost)
    };
    format!("{why}; {}", api.stuck.lock().unwrap())
}

fn too_slow_reason(cap: Duration, wall_s: f64, answered: usize, total: usize) -> String {
    format!("too slow: {answered} of {total} commands answered in {wall_s:.0} s, {:.2} cmd/s (cap {} s)", answered as f64 / wall_s.max(1e-9), cap.as_secs())
}

/// Runs the command list at fixed concurrency; commands with one key never overtake each other.
async fn write_phase(api: Arc<Api>, cmds: &[Cmd], concurrency: usize, resolve_timeout: Duration, stall_limit: Duration, cap: Duration) -> (WritePhase, Arc<Mutex<Shared>>, Option<Instant>) {
    let sh = Arc::new(Mutex::new(Shared::default()));
    let writes = Arc::new(Semaphore::new(concurrency));
    let polls = Arc::new(Semaphore::new(concurrency));
    let mut last: HashMap<String, oneshot::Receiver<()>> = HashMap::new();
    let mut handles = Vec::with_capacity(cmds.len());
    let start = Instant::now();
    let guard = spawn_stall_guard(api.clone(), stall_limit, cap);
    for cmd in cmds {
        let prev = last.remove(&cmd.key);
        let (tx, rx) = oneshot::channel();
        last.insert(cmd.key.clone(), rx);
        let (api, sh, cmd, writes, polls) = (api.clone(), sh.clone(), cmd.clone(), writes.clone(), polls.clone());
        handles.push(tokio::spawn(async move {
            if let Some(p) = prev {
                let _ = p.await;
            }
            let _ = send(api, cmd, sh, resolve_timeout, writes, polls).await;
            let _ = tx.send(());
        }));
    }
    for h in handles {
        let _ = h.await;
    }
    guard.abort();
    let wall = start.elapsed().as_secs_f64();
    let s = sh.lock().unwrap();
    let stalled = api.halted().then(|| halt_reason(&api, cap, wall, s.recs.len(), cmds.iter().filter(|c| !c.path.is_empty()).count(), s.skipped_dead, s.lost));
    let all: Vec<u64> = s.recs.iter().map(|r| r.us).collect();
    let mut kinds: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for r in &s.recs {
        kinds.entry(r.kind.clone()).or_default().push(r.us);
    }
    let last_ack = s.recs.iter().map(|r| r.ack).max();
    let phase = WritePhase {
        commands: s.recs.len() as u64,
        wall_s: round3(wall),
        per_s: round3(s.recs.len() as f64 / wall.max(1e-9)),
        latency: summarize(&all),
        by_kind: kinds.iter().map(|(k, v)| (k.clone(), summarize(v))).collect(),
        status_counts: s.status_counts.clone(),
        ok: s.ok,
        expected_refusals: s.refused,
        unexpected: s.unexpected,
        errors: s.errors,
        unanswered: s.unanswered,
        skipped_behind_unanswered: s.skipped_behind_unanswered,
        awaits: s.awaits,
        await_wait: summarize(&s.await_us),
        await_timeouts: s.await_timeouts,
        conflict_retries: s.conflict_retries,
        samples: s.samples.clone(),
        skipped_dead_capture: s.skipped_dead,
        lost_captures: s.lost,
        capture_losses: s.losses.clone(),
        capture_clashes: api.clash_count(),
        stalled,
    };
    drop(s);
    (phase, sh, last_ack)
}

fn stall_reason(limit: Duration, answered: usize, total: usize, skipped_dead: u64, lost: u64) -> String {
    format!("stalled: no command answered and no await resolved for {} s; {answered} of {total} commands answered, {skipped_dead} skipped after {lost} lost captures", limit.as_secs())
}

/// A clash has two possible causes, an await that fits several rows or a read side listing a row twice, so it names neither side.
fn clash_reason(phase: &str, clashes: u64, first: Option<&Clash>) -> Option<String> {
    (clashes > 0).then(|| {
        let rows = first.map(|c| format!("; first clash: capture {} kept row {}, a later match named row {}", c.capture, c.kept, c.later)).unwrap_or_default();
        format!("ambiguous await or duplicate rows in the {phase} phase: {clashes} matches named another row than the one their capture already held (first row kept){rows}")
    })
}

/// Why a phase's numbers are not a speed result, or None when they are.
fn cascade_reason(phase: &str, skipped_dead: u64, lost: u64, timeouts: u64) -> Option<String> {
    (lost > 0).then(|| format!("cascade in the {phase} phase: {lost} captures lost ({timeouts} await timeouts), {skipped_dead} commands skipped because of them"))
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

async fn read_phase(api: Arc<Api>, w: &Workload, concurrency: usize) -> ReadPhase {
    let sem = Arc::new(Semaphore::new(concurrency));
    let out: ReadTally = Arc::new(Mutex::new(Default::default()));
    let mut skipped = 0;
    let mut handles = Vec::new();
    let start = Instant::now();
    let guard = spawn_stall_guard(api.clone(), STALL_LIMIT, phase_cap(MIXED_CAP_AT_QUARTER, w.meta.scale));
    for (i, q) in w.queries.iter().enumerate() {
        if api.halted() {
            break;
        }
        let Ok(path) = api.resolve_path(&q.path) else {
            skipped += 1;
            continue;
        };
        let permit = sem.clone().acquire_owned().await.unwrap();
        let (api, out, q) = (api.clone(), out.clone(), q.clone());
        handles.push(tokio::spawn(async move {
            let t0 = Instant::now();
            let r = api.get(&path).await;
            let us = t0.elapsed().as_micros() as u64;
            if r.is_ok() {
                api.tick();
            }
            let mut o = out.lock().unwrap();
            match r {
                Ok(a) => {
                    o.0.entry(q.kind.clone()).or_default().push(us);
                    if a.status != q.expect {
                        o.1 += 1;
                        if o.3.len() < 20 {
                            o.3.push(Unexpected { seq: i as u64, kind: format!("{} {}", q.kind, path), expect: q.expect, got: a.status, body: a.raw.chars().take(300).collect() });
                        }
                    }
                }
                Err(e) => {
                    o.2 += 1;
                    if o.3.len() < 20 {
                        o.3.push(Unexpected { seq: i as u64, kind: q.kind.clone(), expect: q.expect, got: 0, body: e.to_string() });
                    }
                }
            }
            drop(permit);
        }));
    }
    for h in handles {
        let _ = h.await;
    }
    guard.abort();
    let wall = start.elapsed().as_secs_f64();
    let o = out.lock().unwrap();
    let all: Vec<u64> = o.0.values().flatten().copied().collect();
    ReadPhase {
        queries: all.len() as u64,
        wall_s: round3(wall),
        per_s: round3(all.len() as f64 / wall.max(1e-9)),
        latency: summarize(&all),
        by_kind: o.0.iter().map(|(k, v)| (k.clone(), summarize(v))).collect(),
        unexpected: o.1,
        errors: o.2,
        skipped,
        samples: o.3.clone(),
        stalled: api.halted().then(|| format!("the read phase was stopped: {} of {} queries answered in {wall:.0} s", all.len(), w.queries.len())),
    }
}

/// Polls the timer list and notes when each id first shows up.
fn spawn_timer_observer(api: Arc<Api>, queries: Vec<String>, key: Vec<String>, page_size: u32, stop: Arc<AtomicBool>) -> (Arc<Mutex<HashMap<String, Instant>>>, tokio::task::JoinHandle<()>) {
    let seen: Arc<Mutex<HashMap<String, Instant>>> = Arc::new(Mutex::new(HashMap::new()));
    let s2 = seen.clone();
    let key = if key.is_empty() { vec!["id".to_string()] } else { key };
    let h = tokio::spawn(async move {
        while !stop.load(Ordering::Relaxed) {
            for query in &queries {
                if let Ok((rows, _)) = api.scan(query, page_size).await {
                    let now = Instant::now();
                    let mut s = s2.lock().unwrap();
                    for r in rows {
                        let parts: Option<Vec<&str>> = key.iter().map(|k| r.get(k).and_then(Value::as_str)).collect();
                        if let Some(parts) = parts {
                            s.entry(parts.join("|")).or_insert(now);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    (seen, h)
}

fn lag(expected: &[(String, Instant)], seen: &HashMap<String, Instant>) -> Lag {
    let mut us = Vec::new();
    for (id, due) in expected {
        if let Some(t) = seen.get(id) {
            us.push(t.saturating_duration_since(*due).as_micros() as u64);
        }
    }
    Lag { tracked: expected.len() as u64, observed: us.len() as u64, lag: summarize(&us), ..Default::default() }
}

/// Timer lag from the due moment: the later of answer + delay and the row first showing. A timer
/// counts as seen at the earliest sighting, by the observer's poll or by a gated await.
fn timer_lag(due: &[(String, Instant)], visible: &[(String, Instant)], observed: &HashMap<String, Instant>, witnessed: &[(String, Instant)]) -> Lag {
    let first = |list: &[(String, Instant)]| {
        let mut m: HashMap<String, Instant> = HashMap::new();
        for (id, t) in list {
            m.entry(id.clone()).and_modify(|x| *x = (*x).min(*t)).or_insert(*t);
        }
        m
    };
    let (visible, witnessed) = (first(visible), first(witnessed));
    let (mut us, mut hop, mut by_await) = (Vec::new(), Vec::new(), 0);
    for (id, at) in due {
        let seen = match (observed.get(id), witnessed.get(id)) {
            (Some(o), Some(w)) => Some(*o.min(w)),
            (Some(o), None) => Some(*o),
            (None, Some(w)) => {
                by_await += 1;
                Some(*w)
            }
            (None, None) => None,
        };
        let Some(seen) = seen else { continue };
        // A row seen with its effect before the due poll saw it was due by then at the latest.
        let due_at = visible.get(id).map_or(*at, |v| (*at).max((*v).min(seen)));
        hop.push(due_at.saturating_duration_since(*at).as_micros() as u64);
        us.push(seen.saturating_duration_since(due_at).as_micros() as u64);
    }
    Lag {
        tracked: due.len() as u64,
        observed: us.len() as u64,
        lag: summarize(&us),
        due_after_answer: (!visible.is_empty()).then(|| summarize(&hop)),
        seen_by_await_only: by_await,
        ..Default::default()
    }
}

const DRAIN_MARKERS: usize = 128;
/// A scanned probe pages through a whole list, so fewer markers keep the drain polls light.
const DRAIN_SCAN_MARKERS: usize = 16;
const DRAIN_NEWEST: usize = 16;
const DRAIN_POLLS: usize = 4;

struct Marker {
    /// How many accepted writes were answered up to and including this one.
    rank: u64,
    filled: crate::workload::Filled,
    scan: Option<u32>,
}

/// Marker writes spread over the write phase, the newest always among them. Only a key's last
/// write in the phase qualifies, so no later write of the phase can hide its effect.
fn drain_markers(head: &[Cmd], accepted: &[Accepted], probes: &[crate::workload::Probe]) -> Vec<Marker> {
    let mut last_seq: HashMap<&str, u64> = HashMap::new();
    for c in head.iter().filter(|c| !c.path.is_empty()) {
        last_seq.insert(&c.key, c.seq);
    }
    let mut by_ack: Vec<&Accepted> = accepted.iter().collect();
    by_ack.sort_by_key(|a| a.ack);
    let eligible: Vec<Marker> = by_ack
        .iter()
        .enumerate()
        .filter(|(_, a)| last_seq.get(a.key.as_str()) == Some(&a.seq))
        .filter_map(|(i, a)| {
            let p = probes.iter().find(|p| p.kind == a.kind)?;
            Some(Marker { rank: i as u64 + 1, filled: p.fill(a.id.as_deref(), &a.body)?, scan: p.scan })
        })
        .collect();
    let limit = if eligible.iter().any(|m| m.scan.is_some()) { DRAIN_SCAN_MARKERS } else { DRAIN_MARKERS };
    if eligible.len() <= limit {
        return eligible;
    }
    let spread = limit - DRAIN_NEWEST.min(limit);
    let newest_from = eligible.len() - DRAIN_NEWEST.min(limit);
    let mut keep: Vec<usize> = (0..spread).map(|k| k * newest_from / spread.max(1)).chain(newest_from..eligible.len()).collect();
    keep.dedup();
    let mut picked = Vec::with_capacity(keep.len());
    for (i, m) in eligible.into_iter().enumerate() {
        if keep.binary_search(&i).is_ok() {
            picked.push(m);
        }
    }
    picked
}

/// Polls every marker until it shows. Those missing in the first round were not applied when the
/// write phase ended; the lowest of them marks where the backlog began.
async fn measure_drain(api: Arc<Api>, markers: Vec<Marker>, accepted: u64, t_end: Instant, timeout: Duration) -> Drain {
    let markers: Vec<Arc<Marker>> = markers.into_iter().map(Arc::new).collect();
    let mut seen: Vec<Option<Instant>> = vec![None; markers.len()];
    let slots = Arc::new(Semaphore::new(DRAIN_POLLS));
    let deadline = Instant::now() + timeout;
    let mut backlog_from: Option<Option<u64>> = None;
    while seen.iter().any(Option::is_none) && Instant::now() < deadline {
        let mut handles = Vec::new();
        for (i, m) in markers.iter().enumerate().filter(|(i, _)| seen[*i].is_none()) {
            let (api, m, slots) = (api.clone(), m.clone(), slots.clone());
            handles.push(tokio::spawn(async move {
                let _slot = slots.acquire_owned().await.unwrap();
                (i, probe_seen(&api, &m.filled, m.scan).await)
            }));
        }
        for h in handles {
            if let Ok((i, at)) = h.await {
                seen[i] = at;
            }
        }
        if backlog_from.is_none() {
            backlog_from = Some(markers.iter().zip(&seen).filter(|(_, s)| s.is_none()).map(|(m, _)| m.rank).min());
        }
        if seen.iter().any(Option::is_none) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let all_seen = seen.iter().all(Option::is_some);
    let drain_s = all_seen.then(|| seen.iter().flatten().map(|t| t.saturating_duration_since(t_end)).max().unwrap_or_default().as_secs_f64());
    let backlog = backlog_from.flatten().map_or(0, |r| accepted + 1 - r);
    Drain {
        method: "markers".into(),
        drain_s: drain_s.map(round3),
        backlog: all_seen.then_some(backlog),
        projection_per_s: drain_s.filter(|d| backlog > 0 && *d > 0.0).map(|d| round3(backlog as f64 / d)),
        accepted,
        markers: markers.len() as u64,
        markers_seen: seen.iter().flatten().count() as u64,
    }
}

/// The write phase, the drain, then the mixed phase on a caught-up read side.
struct Phases {
    write: WritePhase,
    drain: Option<Drain>,
    mixed: Option<MixedPhase>,
    sh: Arc<Mutex<Shared>>,
    last_ack: Option<Instant>,
    /// Lost captures: the numbers are not a speed result.
    failure: Option<String>,
    stalled: Option<String>,
}

async fn timed_phases(api: Arc<Api>, w: &Workload, o: &RunOpts, probes: &[crate::workload::Probe], mock_state: Option<&mock::Shared>) -> Phases {
    let mixed_ops = o.mixed_ops.unwrap_or_else(|| ((3000.0 * w.meta.scale).round() as u64).max(200));
    let tail_writes = if o.mix_read_pct == 0 || w.queries.is_empty() { 0 } else { mixed_ops * (100 - o.mix_read_pct as u64) / 100 };
    let (head, tail) = split_tail(&w.commands, tail_writes as usize);
    println!("  [{}/{}] write {} commands at concurrency {}", o.app, o.target, head.len(), o.write_concurrency);
    let (write, sh, mut last_ack) = write_phase(api.clone(), head, o.write_concurrency, o.resolve_timeout, STALL_LIMIT, phase_cap(WRITE_CAP_AT_QUARTER, w.meta.scale)).await;
    println!("    {:.1} cmd/s, p95 {:.1} ms, {} unexpected, {} errors, {} without an answer in time", write.per_s, write.latency.p95_ms, write.unexpected, write.errors, write.unanswered);
    let mut failure = clash_reason("write", write.capture_clashes, api.clash_at(0).as_ref()).or_else(|| cascade_reason("write", write.skipped_dead_capture, write.lost_captures, write.await_timeouts));
    if let Some(why) = write.stalled.clone() {
        return Phases { write, drain: None, mixed: None, sh, last_ack, failure, stalled: Some(why) };
    }

    let t_end = last_ack.unwrap_or_else(Instant::now);
    let (markers, accepted) = {
        let s = sh.lock().unwrap();
        (drain_markers(head, &s.accepted, probes), s.accepted.len() as u64)
    };
    println!("  [{}/{}] drain ({} markers)", o.app, o.target, markers.len());
    let drain = if !markers.is_empty() {
        measure_drain(api.clone(), markers, accepted, t_end, o.catchup_timeout).await
    } else if tail.is_empty() {
        let deadline = Instant::now() + o.catchup_timeout;
        let mut d = Drain { method: "totals".into(), accepted, ..Default::default() };
        while Instant::now() < deadline {
            if verify::converged(&api, &w.checks, mock_state).await {
                d.drain_s = Some(round3(t_end.elapsed().as_secs_f64()));
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        d
    } else {
        Drain { method: "none".into(), accepted, ..Default::default() }
    };
    match (drain.drain_s, drain.projection_per_s) {
        (Some(d), Some(r)) => println!("    drained {} writes in {d:.2} s, {r:.0} writes/s", drain.backlog.unwrap_or(0)),
        (Some(d), None) => println!("    caught up {d:.2} s after the last write, no backlog to time"),
        _ => println!("    not drained ({} of {} markers seen, method {})", drain.markers_seen, drain.markers, drain.method),
    }

    let mut mixed = None;
    if !tail.is_empty() {
        let reads = mixed_ops.saturating_sub(tail.iter().filter(|c| !c.path.is_empty()).count() as u64);
        println!("  [{}/{}] mixed {} reads and {} writes at concurrency {}", o.app, o.target, reads, tail.iter().filter(|c| !c.path.is_empty()).count(), o.mixed_concurrency);
        let (m, msh, mixed_last) = mixed_phase(api.clone(), tail, w, reads, o, probes).await;
        println!(
            "    reads {:.1} q/s p95 {:.1} ms, writes {:.1} cmd/s p95 {:.1} ms, freshness p95 {:.0} ms ({} of {} seen)",
            m.read_per_s, m.read_latency.p95_ms, m.write_per_s, m.write_latency.p95_ms, m.freshness.lag.p95_ms, m.freshness.observed, m.freshness.tracked
        );
        let first_mixed_clash = api.clash_at(api.clash_count().saturating_sub(m.capture_clashes));
        failure = failure.or_else(|| clash_reason("mixed", m.capture_clashes, first_mixed_clash.as_ref())).or_else(|| cascade_reason("mixed", m.skipped_dead_capture, m.lost_captures, m.await_timeouts));
        let stalled = m.stalled.clone();
        {
            let ms = msh.lock().unwrap();
            let mut s = sh.lock().unwrap();
            s.timer_due.extend(ms.timer_due.iter().cloned());
            s.timer_visible.extend(ms.timer_visible.iter().cloned());
            s.timer_witnessed.extend(ms.timer_witnessed.iter().cloned());
            s.outbound_acks.extend(ms.outbound_acks.iter().cloned());
        }
        last_ack = last_ack.max(mixed_last);
        mixed = Some(m);
        if stalled.is_some() {
            return Phases { write, drain: Some(drain), mixed, sh, last_ack, failure, stalled };
        }
    }
    Phases { write, drain: Some(drain), mixed, sh, last_ack, failure, stalled: None }
}

pub async fn run(cfg: &Config, w: &Workload, o: &RunOpts) -> Result<RunResult> {
    let mut res = RunResult {
        app: o.app.clone(),
        target: o.target.clone(),
        repeat: o.repeat,
        repeats_planned: o.repeats_planned,
        started: chrono::Local::now().to_rfc3339(),
        workload: w.meta.clone(),
        write_concurrency: o.write_concurrency,
        read_concurrency: o.read_concurrency,
        notes: cfg.notes_for(&o.app, &o.target),
        stores_in_memory: stack::stores_in_memory(),
        ..Default::default()
    };
    if machine::disk_free_gb() < machine::MIN_FREE_GB {
        bail!("only {} GB free on /, need {} GB", machine::disk_free_gb(), machine::MIN_FREE_GB);
    }

    println!("  [{}/{}] prepare ({:?})", o.app, o.target, o.source);
    let st: Stack = stack::prepare_as(cfg, &o.app, &o.target, o.source, o.stack_prefix.as_deref())?;
    res.source = st.source.clone();
    let mock_base = format!("http://host.docker.internal:{}", cfg.ports.mock);
    let env = stack::wiring_env(cfg, &o.app, &mock_base)?;
    stack::write_compose(&st, cfg.ports.api, &env)?;
    let power = machine::PowerWatch::start();
    let outcome = run_stack(cfg, w, o, &st, &env, &mut res).await;
    res.power_warnings = power.finish();
    res.noisy |= !res.power_warnings.is_empty();
    println!("  [{}/{}] tear down", o.app, o.target);
    if !o.keep {
        if let Err(e) = stack::down(&st, &["--rmi", "local"]) {
            eprintln!("  teardown failed: {e}");
        }
        let _ = std::fs::remove_dir_all(&st.dir);
    } else {
        println!("  stack kept: cd {} && docker compose -p {} -f compose.bench.yaml down -v --rmi local", st.compose_dir.display(), st.project);
    }
    res.machine_after = machine::snapshot();
    if let Err(e) = outcome {
        res.error = Some(format!("{e:#}"));
    }
    Ok(res)
}

async fn run_stack(cfg: &Config, w: &Workload, o: &RunOpts, st: &Stack, env: &BTreeMap<String, String>, res: &mut RunResult) -> Result<()> {
    let _ = stack::down(st, &[]);
    println!("  [{}/{}] build", o.app, o.target);
    let niced = preflight().await?;
    let t = Instant::now();
    stack::compose(st, &["build"], niced)?;
    res.build_s = round3(t.elapsed().as_secs_f64());

    let (verdict, noisy) = gate(&st.project, o.allow_noisy).await;
    res.noisy = noisy;
    res.machine_before = machine::snapshot();
    res.machine_before.verdict = verdict;

    let mock = if env.is_empty() { None } else { Some(mock::start(cfg.ports.mock, o.mock_fail_first).await?) };
    let base = format!("http://127.0.0.1:{}", cfg.ports.api);
    let api = Arc::new(Api::new(&base, &cfg.webhook_secret, o.write_concurrency.max(o.read_concurrency))?);
    println!("  [{}/{}] boot", o.app, o.target);
    let t = Instant::now();
    stack::compose(st, &["up", "-d"], false)?;
    if let Err(e) = stack::wait_ready(&api.client, &base, o.boot_timeout).await {
        let logs = stack::compose(st, &["logs", "--tail", "40"], false).unwrap_or_default();
        bail!("{e}\n{}", stack::tail(&logs, 40));
    }
    res.boot_s = round3(t.elapsed().as_secs_f64());
    res.process_shape = stack::process_shape(st);
    res.worker_alive_s = stack::wait_worker_alive(st, o.boot_timeout).await?.map(|d| round3(d.as_secs_f64()));
    println!("  [{}/{}] process shape {} (worker alive {:?} s after the api)", o.app, o.target, res.process_shape, res.worker_alive_s);

    let stop = Arc::new(AtomicBool::new(false));
    let ob = &w.meta.observers;
    let observer = ob.timer_query.as_ref().map(|q| {
        let queries = std::iter::once(q.clone()).chain(ob.timer_more_queries.iter().cloned()).collect();
        spawn_timer_observer(api.clone(), queries, ob.timer_key.clone(), ob.timer_page_size.unwrap_or(200), stop.clone())
    });

    let mock_state = mock.as_ref().map(|m| &m.0);
    let probes = crate::apps::probes(&o.app);
    let ph = timed_phases(api.clone(), w, o, &probes, mock_state).await;
    res.write = ph.write;
    res.drain = ph.drain;
    res.mixed = ph.mixed;
    let (sh, last_ack, failure) = (ph.sh, ph.last_ack, ph.failure);
    if let Some(why) = ph.stalled {
        if let Some((_, task)) = &mock {
            task.abort();
        }
        bail!(why);
    }

    println!("  [{}/{}] catch-up", o.app, o.target);
    let t_last = last_ack.unwrap_or_else(Instant::now);
    let deadline = Instant::now() + o.catchup_timeout;
    while Instant::now() < deadline {
        if verify::converged(&api, &w.checks, mock_state).await {
            res.catchup_s = Some(round3(t_last.elapsed().as_secs_f64()));
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Timers and outbound calls: wait until each tracked one shows, or the catch-up budget ends.
    let (timer_due, witnessed, outbound_acks) = {
        let s = sh.lock().unwrap();
        (s.timer_due.clone(), s.timer_witnessed.clone(), s.outbound_acks.clone())
    };
    if let Some((seen, handle)) = observer {
        while Instant::now() < deadline {
            let all = { let s = seen.lock().unwrap(); timer_due.iter().all(|(id, _)| s.contains_key(id) || witnessed.iter().any(|(w, _)| w == id)) };
            if all {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        stop.store(true, Ordering::Relaxed);
        let _ = handle.await;
        let visible = sh.lock().unwrap().timer_visible.clone();
        res.timers = Some(timer_lag(&timer_due, &visible, &seen.lock().unwrap(), &witnessed));
    }
    if let Some((m, _)) = &mock {
        if !outbound_acks.is_empty() {
            while Instant::now() < deadline && !{ let s = m.lock().unwrap(); outbound_acks.iter().all(|(t, _)| s.delivered.contains_key(t)) } {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let delivered = m.lock().unwrap().delivered.clone();
            res.outbound = Some(lag(&outbound_acks, &delivered));
        }
    }

    println!("  [{}/{}] verify", o.app, o.target);
    let vstart = Instant::now();
    loop {
        res.verify = verify::verify(&api, &w.checks, mock_state).await;
        res.verify_pass = res.verify.iter().all(|c| c.pass);
        if res.verify_pass || vstart.elapsed() > Duration::from_secs(60) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if res.verify_pass {
        res.verified_after_s = Some(round3(t_last.elapsed().as_secs_f64()));
    }
    for c in res.verify.iter().filter(|c| !c.pass) {
        println!("    FAIL {}: {}", c.name, c.detail.chars().take(400).collect::<String>());
    }

    if !w.queries.is_empty() {
        println!("  [{}/{}] read {} queries at concurrency {}", o.app, o.target, w.queries.len(), o.read_concurrency);
        res.read = read_phase(api.clone(), w, o.read_concurrency).await;
        println!("    {:.1} q/s, p95 {:.1} ms, {} unexpected", res.read.per_s, res.read.latency.p95_ms, res.read.unexpected);
        res.error = res.error.take().or_else(|| res.read.stalled.clone());
    }
    if let Some((m, task)) = mock {
        res.mock = mock::summary(&m);
        task.abort();
    }
    // Lost captures leave part of the workload unsent: the numbers are not a speed result.
    if let Some(why) = failure {
        bail!(why);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(seq: u64, key: &str, path: &str) -> Cmd {
        serde_json::from_value(serde_json::json!({"seq": seq, "key": key, "kind": "k", "path": path, "body": null, "expect": 200})).unwrap()
    }

    fn api() -> Arc<Api> {
        Arc::new(Api::new("http://127.0.0.1:9", "s", 1).unwrap())
    }

    #[test]
    fn a_failed_capture_is_lost_once_with_the_answer_that_named_its_source() {
        let api = api();
        let mut s = Shared::default();
        let checkout = Unexpected { seq: 1, kind: "check-out-copy".into(), expect: 200, got: 409, body: "{\"errorCode\":\"GUARD_VIOLATION\"}".into() };
        s.last_by_ref.insert("copy-1".into(), checkout.clone());
        let c = cmd(2, "loan-1", "");
        s.lose(&api, Some("loan-1"), &c, "no row".into(), &["copy-1".into()]);
        s.lose(&api, Some("loan-1"), &c, "again".into(), &["copy-1".into()]);
        assert_eq!(s.lost, 1);
        assert!(api.is_dead("loan-1"));
        assert_eq!(s.losses[0].source_answer.as_ref().unwrap().got, 409);
        api.capture("ok", "x");
        s.lose(&api, Some("ok"), &c, "late".into(), &[]);
        assert_eq!(s.lost, 1, "a capture that arrived is never lost");
    }

    #[tokio::test]
    async fn an_await_needing_a_lost_capture_gives_up_at_once() {
        let api = api();
        api.kill("loan-1");
        let r: crate::workload::Resolve = serde_json::from_value(serde_json::json!({"query": "c/list?id=$loan-1", "page_size": 50, "match_field": "id", "match_value": "x", "field": "id", "capture": "fee-1"})).unwrap();
        let t0 = Instant::now();
        let miss = resolve(&api, &r, Duration::from_secs(60), &Semaphore::new(1)).await.unwrap_err();
        assert_eq!(miss, Miss::Dead("loan-1".into()));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_body_needing_a_lost_capture_is_skipped_and_loses_its_own() {
        let api = api();
        api.kill("loan-1");
        let mut c = cmd(3, "loan-1", "c/renew");
        c.body = serde_json::json!({"id": "$loan-1"});
        c.capture = Some("next".into());
        let sh = Arc::new(Mutex::new(Shared::default()));
        let sem = || Arc::new(Semaphore::new(1));
        assert!(send(api.clone(), c, sh.clone(), Duration::from_secs(60), sem(), sem()).await.is_none());
        let s = sh.lock().unwrap();
        assert_eq!((s.skipped_dead, s.lost), (1, 1));
        assert!(api.is_dead("next"));
    }

    /// A target whose loan row shows only once its check-out was answered, `delay` after it came in.
    async fn slow_check_out(delay: Duration) -> String {
        use axum::{routing::{get, post}, Router};
        let out = Arc::new(AtomicBool::new(false));
        let seen = out.clone();
        let app = Router::new()
            .route("/check-out", post(move || async move {
                tokio::time::sleep(delay).await;
                out.store(true, Ordering::Relaxed);
                "{\"id\":\"c1\"}"
            }))
            .route("/loans", get(move || async move { if seen.load(Ordering::Relaxed) { "{\"items\":[{\"id\":\"L1\",\"copyId\":\"c1\"}],\"total\":1}" } else { "{\"items\":[],\"total\":0}" } }))
            .route("/return", post(|| async { "{\"id\":\"L1\"}" }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        base
    }

    /// A check-out, and on another key the wait for its loan and the return, with a limit below the check-out's time.
    async fn lend_and_return(copy_known: bool, after: bool) -> WritePhase {
        let api = Arc::new(Api::new(&slow_check_out(Duration::from_millis(900)).await, "s", 4).unwrap());
        let mut out = cmd(1, "copy", "check-out");
        out.mark = Some("out".into());
        if copy_known {
            api.capture("copy", "c1");
        } else {
            out.capture = Some("copy".into());
        }
        let mut listed = cmd(2, "loan", "");
        listed.after = if after { vec!["out".into()] } else { vec![] };
        listed.resolve = Some(crate::workload::Resolve::new("loans?copyId=$copy", 50, "copyId", "$copy", Some("loan")));
        let mut back = cmd(3, "loan", "return");
        back.body = serde_json::json!({"id": "$loan"});
        write_phase(api, &[out, listed, back], 4, Duration::from_millis(400), Duration::from_secs(20), Duration::from_secs(20)).await.0
    }

    #[tokio::test]
    async fn a_wait_has_its_whole_limit_after_the_command_it_waits_for_was_answered() {
        let w = lend_and_return(false, false).await;
        assert_eq!((w.commands, w.await_timeouts, w.lost_captures), (2, 0, 0), "a name that is not captured yet: {:?}", w.samples);
        let w = lend_and_return(true, true).await;
        assert_eq!((w.commands, w.await_timeouts, w.lost_captures), (2, 0, 0), "every name known, the command still unanswered: {:?}", w.samples);
        let w = lend_and_return(true, false).await;
        assert_eq!((w.commands, w.await_timeouts, w.lost_captures), (1, 1, 1), "the limit still ends a wait for something that does not come");
    }

    #[tokio::test]
    async fn a_command_without_an_answer_in_time_is_unknown_and_counts_what_is_skipped_behind_it() {
        let base = slow_check_out(Duration::from_secs(3)).await;
        let api = Arc::new(Api::with_answer_limit(&base, "s", 4, Duration::from_millis(500)).unwrap());
        let mut out = cmd(1, "a", "check-out");
        out.capture = Some("copy".into());
        let mut next = cmd(2, "b", "return");
        next.body = serde_json::json!({"id": "$copy"});
        next.mark = Some("back".into());
        let mut last = cmd(3, "c", "return");
        last.after = vec!["back".into()];
        let w = write_phase(api, &[out, next, last, cmd(4, "d", "return")], 4, Duration::from_secs(20), Duration::from_secs(20), Duration::from_secs(20)).await.0;
        assert_eq!((w.unanswered, w.errors, w.unexpected, w.skipped_behind_unanswered, w.ok), (1, 0, 0, 2, 1), "{:?}", w.samples);
        let r = RunResult { boot_s: 3.0, verify_pass: true, write: w, ..Default::default() };
        assert_eq!((r.exit_code(), r.failures().len()), (1, 1));
        assert!(r.failures()[0].contains("unknown") && r.failures()[0].contains("2 commands"), "{:?}", r.failures());

        let closed = Arc::new(Api::new("http://127.0.0.1:1", "s", 4).unwrap());
        let w = write_phase(closed, &[cmd(1, "a", "x")], 4, Duration::from_secs(20), Duration::from_secs(20), Duration::from_secs(20)).await.0;
        assert_eq!((w.unanswered, w.errors), (0, 1), "a request that never left is an error");
    }

    #[tokio::test]
    async fn a_stalled_phase_ends_and_names_what_it_waited_for() {
        let base = slow_check_out(Duration::from_secs(60)).await;
        let api = Arc::new(Api::new(&base, "s", 4).unwrap());
        api.capture("copy", "c1");
        let mut listed = cmd(7, "loan", "");
        listed.resolve = Some(crate::workload::Resolve::new("loans?copyId=$copy", 50, "copyId", "$copy", Some("loan")));
        let mut back = cmd(8, "b", "return");
        back.body = serde_json::json!({"id": "$loan"});
        let w = write_phase(api, &[listed, back], 4, Duration::from_secs(60), Duration::from_secs(1), Duration::from_secs(60)).await.0;
        let why = w.stalled.unwrap();
        for part in ["1 for a row on the read side", "#7", "loans?copyId=$copy", "1 for an earlier command", "#8", ": loan)"] {
            assert!(why.contains(part), "{part}: {why}");
        }
    }

    #[tokio::test]
    async fn a_command_that_names_nothing_or_answers_wrong_frees_whoever_waits_for_it() {
        let base = slow_check_out(Duration::ZERO).await;
        for path in ["check-out", "nowhere"] {
            let api = Arc::new(Api::new(&base, "s", 4).unwrap());
            let mut first = cmd(1, "a", path);
            first.expect = 201;
            first.mark = Some("done".into());
            let mut next = cmd(2, "b", "return");
            next.after = vec!["done".into()];
            let w = write_phase(api, &[first, next], 4, Duration::from_secs(20), Duration::from_secs(20), Duration::from_secs(20)).await.0;
            assert_eq!((w.commands, w.skipped_dead_capture, w.stalled), (1, 1, None), "{path}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_stall_guard_halts_only_after_a_quiet_limit() {
        let api = api();
        let g = spawn_stall_guard(api.clone(), Duration::from_secs(30), Duration::from_secs(3600));
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            api.tick();
        }
        assert!(!api.halted());
        tokio::time::sleep(Duration::from_secs(40)).await;
        assert!(api.halted());
        g.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_cap_halts_a_phase_that_crawls_but_never_goes_quiet() {
        let api = api();
        let cap = Duration::from_secs(120);
        let g = spawn_stall_guard(api.clone(), Duration::from_secs(30), cap);
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            api.tick();
        }
        assert!(!api.halted(), "100 s of slow progress is under the cap");
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            api.tick();
        }
        assert!(api.halted() && api.capped.load(Ordering::Relaxed));
        let why = halt_reason(&api, cap, 120.0, 240, 9756, 0, 0);
        assert_eq!(why, "too slow: 240 of 9756 commands answered in 120 s, 2.00 cmd/s (cap 120 s); no command waits");
        g.abort();
    }

    #[test]
    fn caps_scale_linearly_with_a_floor() {
        assert_eq!(phase_cap(WRITE_CAP_AT_QUARTER, 0.25), Duration::from_secs(1200));
        assert_eq!(phase_cap(WRITE_CAP_AT_QUARTER, 1.0), Duration::from_secs(4800));
        assert_eq!(phase_cap(WRITE_CAP_AT_QUARTER, 0.01), MIN_CAP);
        assert_eq!(phase_cap(MIXED_CAP_AT_QUARTER, 0.25), Duration::from_secs(600));
    }

    #[test]
    fn a_capture_clash_names_both_rows_and_does_not_blame_the_bench() {
        let api = api();
        api.capture("copy-1", "POLICY");
        api.capture("copy-1", "EXTRA");
        api.capture("copy-1", "THIRD");
        assert!(clash_reason("write", 0, None).is_none());
        let why = clash_reason("write", api.clash_count(), api.clash_at(0).as_ref()).expect("a clash still fails the run");
        assert!(why.starts_with("ambiguous await or duplicate rows in the write phase: 2 "), "{why}");
        assert!(!why.contains("bench bug"), "{why}");
        assert!(why.contains("copy-1") && why.contains("POLICY") && why.contains("EXTRA"), "{why}");
    }

    #[test]
    fn a_run_fails_on_every_kind_of_wrong_answer_and_only_then() {
        let good = || RunResult { boot_s: 3.0, verify_pass: true, verify: vec![CheckResult { name: "rows".into(), pass: true, ..Default::default() }], mixed: Some(MixedPhase::default()), ..Default::default() };
        assert_eq!((good().exit_code(), good().failures()), (0, vec![]));
        let wrong: [fn(&mut RunResult); 9] = [
            |r| r.error = Some("stalled".into()),
            |r| r.verify[0].pass = false,
            |r| r.verify_pass = false,
            |r| r.write.unexpected = 1,
            |r| r.write.await_timeouts = 1,
            |r| r.read.unexpected = 1,
            |r| r.read.errors = 1,
            |r| r.mixed.as_mut().unwrap().write_unexpected = 1,
            |r| r.mixed.as_mut().unwrap().read_errors = 1,
        ];
        for (n, f) in wrong.iter().enumerate() {
            let mut r = good();
            f(&mut r);
            assert_eq!((r.exit_code(), r.failures().len()), (1, 1), "case {n}");
        }
        let unbooted = RunResult { error: Some("api not ready".into()), ..Default::default() };
        assert_eq!(unbooted.exit_code(), 2);
    }

    #[test]
    fn a_cascade_is_a_failure_reason_and_none_without_losses() {
        assert!(cascade_reason("write", 0, 0, 0).is_none());
        assert!(cascade_reason("write", 7, 2, 2).unwrap().contains("2 captures lost"));
        assert!(stall_reason(STALL_LIMIT, 3, 9, 1, 1).starts_with("stalled: "));
    }

    #[test]
    fn the_mixed_wall_ends_at_the_last_operation_not_later() {
        let start = Instant::now();
        let l = LastEnd::default();
        assert_eq!(l.wall(start), Duration::ZERO);
        l.mark();
        let first = l.wall(start);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(l.wall(start), first, "time passing without an operation does not count");
        l.mark();
        assert!(l.wall(start) >= first + Duration::from_millis(30));
    }

    /// A target whose read side applies a fixed number of events per second, however fast writes come.
    struct Fake {
        events: usize,
        applied: usize,
        pending_at_arrival: Vec<usize>,
    }

    async fn fake_target(rate: f64) -> (String, Arc<Mutex<Fake>>) {
        use axum::{extract::{RawQuery, State}, routing::{get, post}, Router};
        let st = Arc::new(Mutex::new(Fake { events: 0, applied: 0, pending_at_arrival: Vec::new() }));
        let add = |State(st): State<Arc<Mutex<Fake>>>| async move {
            let mut f = st.lock().unwrap();
            f.events += 1;
            let pending = f.events - f.applied;
            f.pending_at_arrival.push(pending);
            format!("{{\"id\":\"t{}\"}}", f.events - 1)
        };
        let get_task = |State(st): State<Arc<Mutex<Fake>>>, RawQuery(q): RawQuery| async move {
            let n: Option<usize> = q.as_deref().and_then(|q| q.strip_prefix("id=t")).and_then(|n| n.parse().ok());
            let f = st.lock().unwrap();
            match n.filter(|n| *n < f.applied) {
                Some(n) => format!("{{\"items\":[{{\"id\":\"t{n}\"}}],\"total\":1}}"),
                None => "{\"items\":[],\"total\":0}".to_string(),
            }
        };
        let list = |State(st): State<Arc<Mutex<Fake>>>| async move { format!("{{\"items\":[],\"total\":{}}}", st.lock().unwrap().applied) };
        let app = Router::new().route("/tasks/add-task", post(add)).route("/tasks/get-task", get(get_task)).route("/tasks/list-tasks", get(list)).with_state(st.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let proj = st.clone();
        tokio::spawn(async move {
            let (mut budget, mut last) = (0.0_f64, Instant::now());
            loop {
                tokio::time::sleep(Duration::from_millis(2)).await;
                let now = Instant::now();
                budget += rate * now.duration_since(last).as_secs_f64();
                last = now;
                let mut f = proj.lock().unwrap();
                let step = (budget.floor() as usize).min(f.events - f.applied);
                f.applied += step;
                budget = if f.applied == f.events { 0.0 } else { budget - step as f64 };
            }
        });
        (base, st)
    }

    fn add_tasks(n: usize) -> Workload {
        let commands = (0..n)
            .map(|i| serde_json::from_value(serde_json::json!({"seq": i, "key": format!("k{i}"), "kind": "add-task", "path": "tasks/add-task", "body": {"title": format!("x{i}")}, "expect": 200})).unwrap())
            .collect();
        let queries = vec![crate::workload::Query { kind: "list".into(), path: "tasks/list-tasks".into(), expect: 200 }];
        Workload { meta: crate::workload::Meta { scale: 0.25, seed: 1, ..Default::default() }, commands, queries, checks: vec![] }
    }

    fn fake_opts() -> RunOpts {
        RunOpts {
            app: "todo".into(),
            target: "fake".into(),
            repeat: 1,
            repeats_planned: 1,
            source: Source::Generate,
            write_concurrency: 16,
            read_concurrency: 16,
            allow_noisy: true,
            keep: false,
            mock_fail_first: 0.0,
            mix_read_pct: 90,
            mixed_concurrency: 16,
            mixed_ops: Some(400),
            catchup_timeout: Duration::from_secs(60),
            resolve_timeout: Duration::from_secs(10),
            boot_timeout: Duration::from_secs(10),
            stack_prefix: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn freshness_is_timed_after_the_write_backlog_drained_and_the_drain_is_reported_on_its_own() {
        const RATE: f64 = 400.0;
        let (base, fake) = fake_target(RATE).await;
        let api = Arc::new(Api::new(&base, "s", 16).unwrap());
        let w = add_tasks(2440);
        let ph = timed_phases(api, &w, &fake_opts(), &crate::apps::probes("todo"), None).await;
        assert!(ph.stalled.is_none() && ph.failure.is_none());
        let head = ph.write.commands as usize;
        assert_eq!(head, 2400, "the last 40 writes belong to the mixed phase");
        let backlog = fake.lock().unwrap().pending_at_arrival[head - 1];
        assert!(backlog > 300, "the fake must leave a backlog behind the write phase, left {backlog}");

        let want_s = backlog as f64 / RATE;
        let m = ph.mixed.unwrap();
        assert!(m.freshness.observed > 0);
        let fresh_p95_s = m.freshness.lag.p95_ms / 1000.0;
        assert!(fresh_p95_s < 0.5 && fresh_p95_s < want_s / 4.0, "freshness p95 {fresh_p95_s} s holds the write backlog ({want_s} s at {RATE}/s)");

        let d = ph.drain.unwrap();
        assert_eq!((d.method.as_str(), d.markers_seen), ("markers", d.markers));
        let drain_s = d.drain_s.unwrap();
        assert!((drain_s - want_s).abs() < 0.35 * want_s + 0.3, "drain {drain_s} s, backlog {backlog} at {RATE}/s gives {want_s} s");
        let measured = d.backlog.unwrap() as f64;
        assert!((measured - backlog as f64).abs() < 0.15 * backlog as f64 + 40.0, "backlog {measured}, the fake had {backlog}");
        let rate = d.projection_per_s.unwrap();
        assert!((rate - RATE).abs() < 0.35 * RATE, "projection rate {rate}, the fake applies {RATE}/s");

    }

    #[test]
    fn a_freshness_probe_is_superseded_only_by_a_later_accepted_write_of_its_key() {
        let mut refused = cmd(4, "q1", "quoting/accept-quote");
        refused.expect = 409;
        let tail = vec![cmd(1, "q1", "quoting/price-quote"), cmd(2, "q2", "quoting/price-quote"), cmd(3, "q1", "quoting/price-quote"), refused.clone(), cmd(5, "q2", "")];
        let last_ok = last_accepted_per_key(&tail);
        let superseded: Vec<u64> = tail.iter().filter(|c| superseded_in(c, &last_ok)).map(|c| c.seq).collect();
        assert_eq!(superseded, vec![1], "the correction #3 hides #1; a refused write and an await hide nothing");
        assert!(!superseded_in(&tail[1], &last_ok) && !superseded_in(&tail[2], &last_ok));
    }

    #[test]
    fn drain_markers_take_only_a_keys_last_write_and_always_the_newest() {
        let now = Instant::now();
        let head: Vec<Cmd> = (0..300).map(|i| cmd(i, &format!("k{}", i % 200), "tasks/add-task")).collect();
        let accepted: Vec<Accepted> = head
            .iter()
            .map(|c| Accepted { seq: c.seq, key: c.key.clone(), kind: "add-task".into(), ack: now + Duration::from_millis(c.seq), id: Some(format!("t{}", c.seq)), body: Value::Null })
            .collect();
        let m = drain_markers(&head, &accepted, &crate::apps::probes("todo"));
        assert_eq!(m.len(), DRAIN_MARKERS);
        assert!(m.iter().all(|x| x.rank > 100), "keys k0..k99 are written again later, so their first writes never mark");
        assert_eq!(m.last().unwrap().rank, 300);
        assert!(m.windows(2).all(|p| p[0].rank < p[1].rank));
    }

    #[test]
    fn a_timer_the_poll_missed_counts_from_the_await_and_lags_from_its_due_moment() {
        let ack = Instant::now();
        let ms = |n| ack + Duration::from_millis(n);
        let due = vec![("c1|r1".to_string(), ack), ("c2|r2".to_string(), ack)];
        let visible = vec![("c1|r1".to_string(), ms(400)), ("c2|r2".to_string(), ms(100))];
        let observed = HashMap::from([("c2|r2".to_string(), ms(350))]);
        let witnessed = vec![("c1|r1".to_string(), ms(700)), ("c2|r2".to_string(), ms(900))];
        let l = timer_lag(&due, &visible, &observed, &witnessed);
        assert_eq!((l.observed, l.seen_by_await_only), (2, 1), "a timer whose row the next step removed before the poll still fired");
        assert_eq!((l.lag.p50_ms.round(), l.lag.max_ms.round()), (250.0, 300.0), "lag runs from the loan showing, not from the check-out answer");
        assert_eq!(l.due_after_answer.unwrap().max_ms.round(), 400.0);
        let old = lag(&due, &observed);
        assert_eq!(old.observed, 1, "the poll alone misses c1");
    }

    #[tokio::test]
    async fn an_await_with_a_witness_records_the_timer_it_saw() {
        use axum::{routing::get, Router};
        let app = Router::new().route("/circulation/list-loans", get(|| async { "{\"items\":[{\"id\":\"L1\",\"readerId\":\"r1\",\"status\":\"reminded\"}],\"total\":1}" }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let api = Arc::new(Api::new(&base, "s", 1).unwrap());
        api.capture("copy", "c1");
        api.capture("reader", "r1");
        let mut c = cmd(1, "loan-1", "");
        c.resolve = Some(crate::workload::Resolve::new("circulation/list-loans?copyId=$copy&statuses=reminded", 100, "readerId", "$reader", Some("loan-1")).witness("$copy|$reader"));
        let sh = Arc::new(Mutex::new(Shared::default()));
        let sem = || Arc::new(Semaphore::new(1));
        assert!(send(api, c, sh.clone(), Duration::from_secs(5), sem(), sem()).await.is_none());
        let s = sh.lock().unwrap();
        assert_eq!(s.timer_witnessed.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["c1|r1"]);
    }

    async fn fake_catalog(rows: &'static str) -> String {
        use axum::{routing::get, Router};
        let app = Router::new().route("/circulation/search-catalog", get(move || async move { rows }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        base
    }

    /// Starts `r` while the only poll permit is held, sets `name` to `first` meanwhile, then frees it.
    async fn resolve_while_captured(api: Arc<Api>, r: crate::workload::Resolve, name: &str, first: &str) {
        let polls = Arc::new(Semaphore::new(1));
        let held = polls.clone().acquire_owned().await.unwrap();
        let task = {
            let (api, polls) = (api.clone(), polls.clone());
            tokio::spawn(async move { resolve_every(&api, &r, Duration::from_secs(5), &polls, Duration::from_millis(20)).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        api.capture(name, first);
        drop(held);
        assert!(task.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn a_resolve_waiting_on_its_permit_never_replaces_a_capture_set_meanwhile() {
        let base = fake_catalog("{\"items\":[{\"id\":\"later\",\"titleId\":\"T\"}],\"total\":1}").await;
        let api = Arc::new(Api::new(&base, "s", 1).unwrap());
        let r = crate::workload::Resolve::new("circulation/search-catalog", 50, "titleId", "T", Some("copy-1"));
        resolve_while_captured(api.clone(), r, "copy-1", "first").await;
        assert_eq!(api.lookup("copy-1").as_deref(), Some("first"));
    }

    #[tokio::test]
    async fn a_first_copy_check_out_waits_for_its_copy_even_when_the_catalog_lists_an_extra_copy_first() {
        let w = crate::apps::generate("library", 0.25, 1).unwrap();
        let c = w.commands.iter().find(|c| c.kind == "check-out-copy" && c.resolve.as_ref().is_some_and(|r| r.query.contains("branches="))).expect("a first-copy check-out");
        let r = c.resolve.clone().unwrap();
        let title = r.query.split("q=").nth(1).unwrap().split('&').next().unwrap();
        let title_key = w.commands.iter().find(|x| x.kind == "catalog-title" && x.capture.as_deref().is_some_and(|k| w.commands.iter().any(|a| a.kind == "await-first-copy" && a.key == k && a.resolve.as_ref().unwrap().query.contains(title)))).unwrap().capture.clone().unwrap();
        // Both copies of the title in the branch; ties on the ordering key fall to the row key, so the extra one comes first.
        let base = fake_catalog("{\"items\":[{\"id\":\"EXTRA\",\"titleId\":\"T\"},{\"id\":\"POLICY\",\"titleId\":\"T\"}],\"total\":2}").await;
        let api = Arc::new(Api::new(&base, "s", 1).unwrap());
        api.capture(&title_key, "T");
        let copy = c.body["id"].as_str().unwrap().trim_start_matches('$').to_string();
        resolve_while_captured(api.clone(), r, &copy, "POLICY").await;
        assert_eq!(api.lookup(&copy).as_deref(), Some("POLICY"), "the check-out must act on the policy copy");
    }

    #[test]
    fn the_tail_holds_the_last_real_writes_with_their_waits() {
        let cmds = vec![cmd(1, "a", "p"), cmd(2, "b", "p"), cmd(3, "a", ""), cmd(4, "a", "p"), cmd(5, "b", "p")];
        let (head, tail) = split_tail(&cmds, 2);
        assert_eq!(head.iter().map(|c| c.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(tail.iter().map(|c| c.seq).collect::<Vec<_>>(), vec![4, 5]);
        let (head, tail) = split_tail(&cmds, 0);
        assert_eq!((head.len(), tail.len()), (5, 0));
        let (head, tail) = split_tail(&cmds, 9);
        assert_eq!((head.len(), tail.len()), (0, 5));
    }
}
