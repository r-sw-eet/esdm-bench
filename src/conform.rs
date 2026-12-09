//! `esdm-bench conform`: level 2 of the conformance family ("load conformance"). C4 replays one
//! golden scenario; this level boots the same app and looks for what a replay cannot see: lost or
//! out-of-order events under concurrent writers, double process-manager dispatch, searches that
//! read the whole read model, missing read-model indexes and 5xx answers on odd input. Every
//! check measures facts (events, store counters, statuses), never latency, so it is not flaky.

use crate::client::{items, Api};
use crate::config::Config;
use crate::mock;
use crate::stack::{self, Source, Stack};
use crate::workload::UNKNOWN_ID;
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

mod contract;

/// Characters EventSourcingDB refuses in a subject; `$` is followed by a dot so no placeholder matches.
pub const MALFORMED_ID: &str = "bad$.~:@ü";
pub const CHECKS: &[&str] = &["concurrency", "narrowing", "duplicate-create", "lost-race", "health", "restart", "odd-inputs"];
/// The family contract checks: opt-in through `--checks contract` or by name, never part of the default.
pub const CONTRACT: &[&str] = contract::CHECKS;
/// The apps of a run without `--app`; external-systems has the creates `duplicate-create` needs.
pub const DEFAULT_APPS: &[&str] = &["directory", "library", "search", "external-systems"];
/// What `--app all` means for level 2.
pub const ALL_APPS: &[&str] = &["todo", "directory", "search", "library", "external-systems"];
/// `contract`: the contract checks and every catalog id; `catalog`: the ids only.
pub const GROUPS: &[&str] = &["contract", "catalog"];
/// A retired or renamed id: its check does not run and the run does not end in 0.
const NOT_IN_THE_CATALOG: &str = "not in esdm-extensions/blueprint/tests.json";
const WRITERS: usize = 16;
/// The 1003 window is 50 rows; a merge without overlap at this size means events came too fast.
const WINDOW_FULL: usize = 45;
/// The time after which a lost race on a boundary is not tried again, so its answer may name fewer than 16 tries.
const WRITE_DEADLINE_S: f64 = 20.0;
const QUIET: Duration = Duration::from_millis(1500);

pub fn catalog_ids() -> impl Iterator<Item = &'static str> {
    contract::catalog::CHECKS.iter().map(|c| c.id)
}

/// What the family test catalog says about its ids, and which of them this run asks for.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    entries: BTreeMap<String, contract::catalog::Entry>,
    proposals: Vec<String>,
    tiers: Vec<String>,
}

impl Selection {
    /// Without a checkout of esdm-extensions beside this one the older checks still run.
    pub fn load(cfg: &Config, proposals: &[String], tiers: &[String]) -> Result<Selection> {
        let entries = match contract::catalog::entries(&cfg.workspace()) {
            Ok(e) => e,
            Err(_) if proposals.is_empty() => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        if let Some(bad) = proposals.iter().find(|p| !entries.values().any(|e| &&e.proposal == p)) {
            bail!("no test of the catalog belongs to proposal {bad}");
        }
        Ok(Selection { entries, proposals: proposals.to_vec(), tiers: tiers.to_vec() })
    }

    /// The black-box ids of the catalog this bench has no check for.
    pub fn without_check(&self) -> Vec<&str> {
        self.entries.values().filter(|e| e.is_blackbox() && !catalog_ids().any(|i| i == e.id)).map(|e| e.id.as_str()).collect()
    }

    fn wants(&self, id: &str, checks: &[String]) -> bool {
        let named = checks.iter().any(|c| c == id || GROUPS.contains(&c.as_str()));
        named && (self.proposals.is_empty() || self.entries.get(id).is_some_and(|e| self.proposals.contains(&e.proposal)))
    }

    /// The apps the chosen ids run on; empty when the run names something else than ids and groups.
    pub fn apps(&self, checks: &[String]) -> Vec<String> {
        if checks.iter().any(|c| !GROUPS.contains(&c.as_str()) && !catalog_ids().any(|i| i == c)) {
            return vec![];
        }
        let chosen: Vec<_> = contract::catalog::CHECKS.iter().filter(|c| self.wants(c.id, checks)).collect();
        let in_tier: Vec<_> = chosen.iter().copied().filter(|c| self.entries.get(c.id).is_some_and(|e| self.tiers.contains(&e.tier))).collect();
        let mut out: Vec<String> = Vec::new();
        for a in if in_tier.is_empty() { chosen } else { in_tier }.into_iter().flat_map(|c| c.apps) {
            if !out.iter().any(|x| x == a) {
                out.push(a.to_string());
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub app: String,
    pub target: String,
    pub api_port: u16,
    pub mock_port: u16,
    pub keep: bool,
    pub source: Source,
    pub checks: Vec<String>,
    pub selection: Selection,
    pub min_rows: usize,
    pub max_rows: usize,
    pub seed_budget: Duration,
    pub boot_timeout: Duration,
    /// Stack dir and compose project prefix.
    pub prefix: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Outcome {
    pub name: String,
    /// The rule the check holds (contract checks name their 1002 section or family rule).
    pub rule: String,
    /// The past bug class this check exists for.
    pub catches: String,
    /// PASS, FAIL or SKIP.
    pub status: String,
    /// A skip the selection itself asks for: the tier was not asked for, or the entry names the other store kind.
    pub outside: bool,
    pub detail: Vec<String>,
    pub secs: f64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Report {
    pub app: String,
    pub target: String,
    pub started: String,
    pub build_s: f64,
    pub boot_s: f64,
    /// The app services and their `APP_ROLE` (see `stack::process_shape`).
    pub process_shape: String,
    /// `--stores-in-memory`: the times of this run do not compare with those of others.
    pub stores_in_memory: bool,
    pub total_s: f64,
    pub checks: Vec<Outcome>,
    pub error: Option<String>,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.error.is_none() && self.checks.iter().all(|c| c.status != "FAIL")
    }
    pub fn verdict(&self) -> &'static str {
        if self.error.is_some() {
            "ERROR"
        } else if !self.passed() {
            "FAIL"
        } else if self.checks.iter().any(|c| c.status == "PASS") {
            "PASS"
        } else {
            "SKIP"
        }
    }
}

/// One run over all its apps, counted per check name: failed once is failed, skipped means it ran nowhere.
pub struct Tally {
    pub passed: Vec<String>,
    pub failed: Vec<String>,
    pub skipped: Vec<(String, String)>,
    /// Selected, but without a result on any app.
    pub unrun: Vec<String>,
    pub runs: [usize; 3],
    broken: bool,
}

impl Tally {
    /// `asked`: the checks the caller named, none for the default set.
    pub fn of(reports: &[Report], asked: &[String]) -> Tally {
        let mut t = Tally { passed: vec![], failed: vec![], skipped: vec![], unrun: vec![], runs: [0; 3], broken: reports.iter().any(|r| r.error.is_some()) };
        let mut by_name: BTreeMap<&str, Vec<&Outcome>> = BTreeMap::new();
        for c in reports.iter().flat_map(|r| &r.checks) {
            by_name.entry(&c.name).or_default().push(c);
            t.runs[match c.status.as_str() { "PASS" => 0, "SKIP" => 2, _ => 1 }] += 1;
        }
        for (name, l) in &by_name {
            if l.iter().any(|c| c.status != "PASS" && c.status != "SKIP") {
                t.failed.push(name.to_string());
            } else if l.iter().any(|c| c.status == "PASS") {
                t.passed.push(name.to_string());
            } else {
                t.skipped.push((name.to_string(), l[0].detail.first().cloned().unwrap_or_default()));
                if asked.iter().any(|a| a == name || reported_as(a).contains(name)) || l.iter().any(|c| !c.outside) {
                    t.unrun.push(name.to_string());
                }
            }
        }
        // A level 2 check reports under names of its own, and always reports.
        let has_result = |a: &str| by_name.contains_key(a) || CHECKS.contains(&a) || contract::catalog::NAMED.iter().any(|n| n.0 == a && by_name.contains_key(n.1));
        t.unrun.extend(asked.iter().filter(|a| !GROUPS.contains(&a.as_str()) && !has_result(a)).cloned());
        t
    }

    pub fn exit_code(&self) -> i32 {
        if self.broken {
            2
        } else if !self.failed.is_empty() {
            1
        } else if !self.unrun.is_empty() || self.passed.is_empty() {
            3
        } else {
            0
        }
    }
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

pub async fn run(cfg: &Config, o: &Opts) -> Result<Report> {
    let t0 = Instant::now();
    let mut rep = Report {
        app: o.app.clone(),
        target: o.target.clone(),
        started: chrono::Local::now().to_rfc3339(),
        stores_in_memory: stack::stores_in_memory(),
        ..Default::default()
    };
    println!("  [{}/{}] prepare", o.app, o.target);
    let st = stack::prepare_as(cfg, &o.app, &o.target, o.source, Some(&o.prefix))?;
    let env = stack::wiring_env(cfg, &o.app, &format!("http://host.docker.internal:{}", o.mock_port))?;
    stack::write_compose(&st, o.api_port, &env)?;
    let outcome = run_stack(cfg, o, &st, &env, &mut rep).await;
    println!("  [{}/{}] tear down", o.app, o.target);
    if o.keep {
        println!(
            "  stack kept: cd {} && docker compose -p {} -f compose.bench.yaml down -v --rmi local",
            st.compose_dir.display(),
            st.project
        );
    } else {
        if let Err(e) = stack::down(&st, &["--rmi", "local"]) {
            eprintln!("  teardown failed: {e}");
        }
        let _ = std::fs::remove_dir_all(&st.dir);
    }
    if let Err(e) = outcome {
        rep.error = Some(format!("{e:#}"));
    }
    rep.total_s = r3(t0.elapsed().as_secs_f64());
    Ok(rep)
}

async fn run_stack(cfg: &Config, o: &Opts, st: &Stack, env: &BTreeMap<String, String>, rep: &mut Report) -> Result<()> {
    let _ = stack::down(st, &[]);
    println!("  [{}/{}] build", o.app, o.target);
    let niced = crate::driver::preflight().await?;
    let t = Instant::now();
    stack::compose(st, &["build"], niced)?;
    rep.build_s = r3(t.elapsed().as_secs_f64());
    let mock = if env.is_empty() { None } else { Some(mock::start(o.mock_port, 0.0).await?) };
    let base = format!("http://127.0.0.1:{}", o.api_port);
    let api = Arc::new(Api::new(&base, &cfg.webhook_secret, WRITERS * 2)?);
    println!("  [{}/{}] boot", o.app, o.target);
    let t = Instant::now();
    stack::track(st);
    stack::compose(st, &["up", "-d"], false)?;
    if let Err(e) = stack::wait_ready(&api.client, &base, o.boot_timeout).await {
        let logs = stack::compose(st, &["logs", "--tail", "40"], false).unwrap_or_default();
        bail!("{e}\n{}", stack::tail(&logs, 40));
    }
    rep.boot_s = r3(t.elapsed().as_secs_f64());
    stack::wait_worker_alive(st, o.boot_timeout).await?;
    rep.process_shape = stack::process_shape(st);
    let stores = Stores::detect(st)?;
    let model = ModelInfo::load(&st.dir.join("model")).unwrap_or_default();
    let plan = plan_for(&o.app);
    let mock_state = mock.as_ref().map(|m| m.0.clone());

    let wants = |c: &str| o.checks.iter().any(|x| x == c);
    if wants("concurrency") {
        let t = Instant::now();
        println!("  [{}/{}] check: concurrent writers", o.app, o.target);
        let mut out = match &plan {
            Some(p) => concurrency(&api, p, mock_state.as_ref()).await,
            None => unfit("no concurrency plan for this app (todo, directory, search and library have one)"),
        };
        out.name = "concurrent-writers".into();
        out.catches = "events committed out of feed order (a feed skips them), lost projections, lost or doubled events, double process-manager dispatch".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    if wants("narrowing") {
        let t = Instant::now();
        println!("  [{}/{}] check: search narrowing", o.app, o.target);
        let mut out = match &plan {
            Some(p) if p.narrow.is_some() => narrowing(&api, p, &stores, o).await,
            _ => unfit("no searched read model planned for this app"),
        };
        out.name = "search-narrowing".into();
        out.catches = "a selective search or lookup that reads the whole read model".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);

        let t = Instant::now();
        let mut out = indexes(&stores, &model);
        out.name = "read-model-indexes".into();
        out.catches = "a read model without the index its query constraints filter on".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    if wants("duplicate-create") {
        let t = Instant::now();
        println!("  [{}/{}] check: duplicate create", o.app, o.target);
        let mut out = duplicate_create(&api).await;
        out.name = "duplicate-create".into();
        out.catches = "a create on a taken id that answers 500 or CONCURRENCY_CONFLICT, or lets two creates through".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    if wants("lost-race") {
        let t = Instant::now();
        println!("  [{}/{}] check: lost-race answers", o.app, o.target);
        let mut out = match &plan {
            Some(p) => lost_race(&api, p).await,
            None => unfit("no contended mutate planned for this app (todo, directory, search and library have one)"),
        };
        out.name = "lost-race-answer".into();
        out.catches = "a contended mutate that answers 500, an unknown 409 code, or CONCURRENCY_CONFLICT without the contract message".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    if wants("health") {
        let t = Instant::now();
        println!("  [{}/{}] check: subscription health", o.app, o.target);
        let mut out = health(&api).await;
        out.name = "subscription-health".into();
        out.catches = "a missing or wrong /health surface, a subscription halted or retrying after a normal run".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    if wants("restart") {
        let t = Instant::now();
        println!("  [{}/{}] check: restart without replay", o.app, o.target);
        let mut out = restart(&api, st, &base, mock_state.as_ref()).await;
        out.name = "restart-without-replay".into();
        out.catches = "a policy, process manager or outbound handler without a durable cursor that replays history after a restart".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    if wants("odd-inputs") {
        let t = Instant::now();
        println!("  [{}/{}] check: odd inputs", o.app, o.target);
        let mut out = odd_inputs(&api, plan.as_ref(), &stores).await;
        out.name = "odd-inputs".into();
        out.catches = "5xx on an unknown or malformed id, an empty body or wrong types; a projection stopped by odd input".into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    // The contract checks come last: each starts from a fresh stack and leaves the stores changed.
    let model = cfg.app(&o.app).ok().map(|a| cfg.workspace().join(&a.model));
    let context = || contract::Ctx { api: &api, st, base: &base, app: &o.app, mock: mock_state.as_ref(), boot_timeout: o.boot_timeout, model: model.clone() };
    let group = if wants("contract") && o.selection.proposals.is_empty() { contract::group(&o.app) } else { vec![] };
    let older: Vec<&&str> = contract::CHECKS.iter().filter(|c| wants(c) || group.contains(*c)).collect();
    // The catalog runs on the stack as it was booted, so it goes first unless a level 2 check used it.
    let untouched = !o.checks.iter().any(|c| CHECKS.contains(&c.as_str()));
    run_catalog(cfg, o, context(), untouched, rep).await?;
    for name in older {
        let t = Instant::now();
        println!("  [{}/{}] contract check: {name}", o.app, o.target);
        let cx = context();
        let mut out = contract::run(name, &cx).await;
        let (rule, catches) = contract::describe(name);
        out.name = name.to_string();
        out.rule = rule.into();
        out.catches = catches.into();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    if let Some((_, task)) = mock {
        task.abort();
    }
    Ok(())
}

async fn run_catalog(cfg: &Config, o: &Opts, cx: contract::Ctx<'_>, untouched: bool, rep: &mut Report) -> Result<()> {
    let chosen: Vec<&contract::catalog::Check> = contract::catalog::CHECKS.iter().filter(|c| o.selection.wants(c.id, &o.checks)).filter(|c| c.apps.contains(&o.app.as_str()) || o.checks.iter().any(|x| x == c.id)).collect();
    if chosen.is_empty() {
        return Ok(());
    }
    let lab = contract::catalog::Lab::new(cx, &o.target, cfg.workspace())?;
    if untouched {
        lab.just_booted();
    }
    for c in chosen {
        let Some(e) = o.selection.entries.get(c.id) else {
            let out = Outcome { name: c.id.to_string(), ..skip(NOT_IN_THE_CATALOG) };
            print_outcome(&out);
            rep.checks.push(out);
            continue;
        };
        let t = Instant::now();
        println!("  [{}/{}] {}", o.app, o.target, c.id);
        let mut out = if !c.apps.contains(&o.app.as_str()) {
            skip(&format!("runs with --app {}", c.apps.join(",")))
        } else if !o.selection.tiers.contains(&e.tier) {
            Outcome { outside: true, ..skip(&format!("tier {}, not among --tier {}", e.tier, o.selection.tiers.join(","))) }
        } else {
            contract::catalog::run(c, e, &lab).await
        };
        out.name = c.id.to_string();
        out.rule = format!("{} ({})", e.reference, e.proposal);
        out.catches = e.then.clone();
        out.secs = r3(t.elapsed().as_secs_f64());
        print_outcome(&out);
        rep.checks.push(out);
    }
    Ok(())
}

fn skip(why: &str) -> Outcome {
    Outcome {
        status: "SKIP".into(),
        detail: vec![why.into()],
        ..Default::default()
    }
}

/// The app has nothing a level 2 check could test; only a check asked for by name must run somewhere.
fn unfit(why: &str) -> Outcome {
    Outcome { outside: true, ..skip(why) }
}

/// The names a level 2 check reports under.
fn reported_as(check: &str) -> &[&str] {
    match check {
        "concurrency" => &["concurrent-writers"],
        "narrowing" => &["search-narrowing", "read-model-indexes"],
        "lost-race" => &["lost-race-answer"],
        "health" => &["subscription-health"],
        "restart" => &["restart-without-replay"],
        _ => &[],
    }
}

fn verdict(problems: Vec<String>, mut info: Vec<String>) -> Outcome {
    let status = if problems.is_empty() { "PASS" } else { "FAIL" };
    let mut detail: Vec<String> = problems.into_iter().take(200).collect();
    detail.append(&mut info);
    Outcome {
        status: status.into(),
        detail,
        ..Default::default()
    }
}

fn print_outcome(o: &Outcome) {
    println!("    {} {} ({:.1} s)", o.status, o.name, o.secs);
    for d in o.detail.iter().take(12) {
        println!("      {}", d.chars().take(300).collect::<String>());
    }
}

// ---------------------------------------------------------------- commands

#[derive(Debug, Clone, Default)]
struct Sent {
    path: String,
    body: Value,
    status: u16,
    id: Option<String>,
    raw: String,
    answer: Value,
    secs: f64,
}

impl Sent {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    fn broken(&self) -> bool {
        self.status == 0 || self.status >= 500
    }
}

/// An answer body on one line: tags dropped, whitespace collapsed (HTML error pages stay readable).
fn brief(raw: &str, n: usize) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if in_tag => {}
            c if c.is_whitespace() => out.push(' '),
            c => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(n).collect()
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn is_conflict(status: u16, body: &Value) -> bool {
    status == 409 && body.pointer("/details/errorCode").and_then(Value::as_str) == Some("CONCURRENCY_CONFLICT")
}

/// One command; a lost optimistic lock is retried like a real client would, with jitter.
async fn fire(api: &Api, path: &str, body: &Value) -> Sent {
    let text = body.to_string();
    let mut attempt: u64 = 0;
    loop {
        attempt += 1;
        match api.post(path, &text, None).await {
            Ok(a) if is_conflict(a.status, &a.body) && attempt < 15 => {
                let jitter = fnv(&format!("{text}{attempt}")) % 40;
                tokio::time::sleep(Duration::from_millis(5 + attempt * 10 + jitter)).await;
            }
            Ok(a) => {
                return Sent {
                    path: path.into(),
                    body: body.clone(),
                    status: a.status,
                    id: a.body.get("id").and_then(Value::as_str).map(String::from),
                    raw: brief(&a.raw, 300),
                    answer: a.body,
                    ..Default::default()
                }
            }
            Err(e) => {
                return Sent {
                    path: path.into(),
                    body: body.clone(),
                    status: 0,
                    id: None,
                    raw: format!("{e:#}"),
                    ..Default::default()
                }
            }
        }
    }
}

/// Sends all commands with `WRITERS` in flight; answers come back in input order.
async fn fire_all(api: &Arc<Api>, cmds: Vec<(String, Value)>) -> Vec<Sent> {
    let sem = Arc::new(Semaphore::new(WRITERS));
    let mut handles = Vec::new();
    for (path, body) in cmds {
        let api = api.clone();
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _p = sem.acquire().await.unwrap();
            fire(&api, &path, &body).await
        }));
    }
    let mut out = Vec::new();
    for h in handles {
        out.push(h.await.unwrap_or_else(|e| Sent {
            path: String::new(),
            body: Value::Null,
            status: 0,
            id: None,
            raw: e.to_string(),
            ..Default::default()
        }));
    }
    out
}

// ---------------------------------------------------------------- the event feed

#[derive(Debug, Clone)]
struct Ev {
    key: String,
    agg_id: String,
    label: String,
    playhead: Option<i64>,
    payload: Value,
}

/// The stack's event type as C4 normalizes it: last dot segment, dashes, lower case.
fn label(raw: &str) -> String {
    raw.rsplit('.').next().unwrap_or(raw).replace('_', "-").to_lowercase()
}

fn to_ev(row: &Value) -> Ev {
    let s = |k: &str| row.get(k).map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_default();
    let agg_id = if row.get("aggregate_id").is_some() { s("aggregate_id") } else { s("aggregateId") };
    let key = match row.get("id") {
        Some(Value::Null) | None => format!("{}|{}|{}", agg_id, s("event"), row.get("payload").cloned().unwrap_or(Value::Null)),
        Some(_) => s("id"),
    };
    Ev {
        key,
        agg_id,
        label: label(&s("event")),
        playhead: row.get("playhead").and_then(Value::as_i64),
        payload: row.get("payload").cloned().unwrap_or(Value::Null),
    }
}

fn label_is(l: &str, want: &str) -> bool {
    l == want || l.ends_with(&format!("-{want}"))
}

fn has_string(v: &Value, token: &str) -> bool {
    match v {
        Value::String(s) => s == token,
        Value::Array(a) => a.iter().any(|x| has_string(x, token)),
        Value::Object(o) => o.values().any(|x| has_string(x, token)),
        _ => false,
    }
}

/// The event log, stitched from the 50-row window polled while the writers run.
#[derive(Default)]
struct Feed {
    log: Vec<Ev>,
    seen: HashSet<String>,
    /// Events that showed up behind an event a reader had already passed: a feed reading by
    /// position would skip them.
    late: Vec<String>,
    overflow: Vec<String>,
    vanished: Vec<String>,
    polls: u64,
    errors: Vec<String>,
    changed: Option<Instant>,
}

impl Feed {
    fn merge(&mut self, window: &[Value]) {
        self.polls += 1;
        let evs: Vec<Ev> = window.iter().rev().map(to_ev).collect();
        let newest_seen = evs.iter().rposition(|e| self.seen.contains(&e.key));
        let before = self.log.len();
        match newest_seen {
            None if !self.log.is_empty() && !evs.is_empty() => {
                if evs.len() >= WINDOW_FULL {
                    self.overflow.push(format!("poll {}: no overlap with the events seen before ({} rows)", self.polls, evs.len()));
                } else {
                    self.vanished
                        .push(format!("poll {}: none of the {} events seen before is in a window of {} rows", self.polls, self.log.len(), evs.len()));
                }
                for e in evs {
                    if self.seen.insert(e.key.clone()) {
                        self.log.push(e);
                    }
                }
            }
            None => {
                for e in evs {
                    if self.seen.insert(e.key.clone()) {
                        self.log.push(e);
                    }
                }
            }
            Some(k) => {
                for (i, e) in evs.into_iter().enumerate() {
                    if self.seen.contains(&e.key) {
                        continue;
                    }
                    if i < k {
                        self.late.push(format!("{} {} (id {}) appeared behind an event already read", e.label, e.agg_id, e.key));
                    }
                    self.seen.insert(e.key.clone());
                    self.log.push(e);
                }
            }
        }
        if self.log.len() != before {
            self.changed = Some(Instant::now());
        }
    }

    fn count(&self, want: &str, pred: impl Fn(&Ev) -> bool) -> usize {
        self.log.iter().filter(|e| label_is(&e.label, want) && pred(e)).count()
    }
}

fn spawn_feed(api: Arc<Api>, feed: Arc<Mutex<Feed>>, stop: Arc<AtomicBool>) -> tokio::task::JoinHandle<()> {
    spawn_feed_every(api, feed, stop, Duration::from_millis(100))
}

fn spawn_feed_every(api: Arc<Api>, feed: Arc<Mutex<Feed>>, stop: Arc<AtomicBool>, pause: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while !stop.load(Ordering::Relaxed) {
            match api.get("_dev/events").await {
                Ok(a) if a.status == 200 => match a.body.as_array() {
                    Some(rows) => feed.lock().unwrap().merge(rows),
                    None => feed
                        .lock()
                        .unwrap()
                        .errors
                        .push(format!("_dev/events answered no array: {}", a.raw.chars().take(120).collect::<String>())),
                },
                Ok(a) => feed.lock().unwrap().errors.push(format!("_dev/events answered {}", a.status)),
                Err(e) => feed.lock().unwrap().errors.push(format!("_dev/events: {e}")),
            }
            tokio::time::sleep(pause).await;
        }
    })
}

/// Waits until `done` holds and the log has not grown for `QUIET`; false on timeout.
async fn settle(feed: &Arc<Mutex<Feed>>, timeout: Duration, done: impl Fn(&Feed) -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        {
            let f = feed.lock().unwrap();
            let quiet = f.changed.map(|c| c.elapsed() >= QUIET).unwrap_or(start.elapsed() >= QUIET);
            if quiet && done(&f) {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

// ---------------------------------------------------------------- app plans

/// What the checks need to know about one app: a create and a rename on a subject, the read side,
/// and the searched read model.
struct Plan {
    app: &'static str,
    create_path: &'static str,
    create_label: &'static str,
    create_body: fn(usize) -> Value,
    /// The token a create's event carries, to find it in the log.
    create_token: fn(&Value) -> String,
    rename_path: &'static str,
    rename_label: &'static str,
    rename_field: &'static str,
    /// A list query whose `total` counts the created rows.
    total_query: &'static str,
    read: Read,
    narrow: Option<Narrow>,
}

enum Read {
    /// `{id}` or `{token}` in the path; one row back.
    One(&'static str),
    /// Page through a list and find rows by id.
    Scan(&'static str),
}

struct Narrow {
    read_model: &'static str,
    seed_path: &'static str,
    seed_body: fn(usize) -> Value,
    /// The probe rows (with rare words or values) go first, so even the smallest seed holds them.
    probes: fn() -> Vec<Value>,
    /// (query, minimum rows it must find).
    queries: fn() -> Vec<(String, u64)>,
    /// Waits for the read side: a query whose `total` counts every seeded row.
    total_query: &'static str,
}

fn plan_for(app: &str) -> Option<Plan> {
    match app {
        "todo" => Some(Plan {
            app: "todo",
            create_path: "tasks/add-task",
            create_label: "task-added",
            create_body: |i| json!({ "title": format!("Conform task {i}") }),
            create_token: |b| b["title"].as_str().unwrap_or("").to_string(),
            rename_path: "tasks/rename-task",
            rename_label: "task-renamed",
            rename_field: "title",
            total_query: "tasks/list-tasks?pageSize=1",
            read: Read::One("tasks/get-task?id={id}"),
            narrow: Some(Narrow {
                read_model: "tasks",
                seed_path: "tasks/add-task",
                seed_body: |i| json!({ "title": format!("Seed task {i}") }),
                probes: Vec::new,
                queries: Vec::new,
                total_query: "tasks/list-tasks?pageSize=1",
            }),
        }),
        "directory" => Some(Plan {
            app: "directory",
            create_path: "listing/list-company",
            create_label: "listed",
            create_body: |i| json!({ "slug": format!("conform-{i}"), "name": format!("Conform Firma {i} GmbH"), "district": "ML", "branchCodes": ["25.62"], "listedOn": "2026-01-01" }),
            create_token: |b| b["slug"].as_str().unwrap_or("").to_string(),
            rename_path: "listing/rename-company",
            rename_label: "renamed",
            rename_field: "name",
            total_query: "listing/find-companies?pageSize=1",
            read: Read::One("listing/get-company-by-slug?slug={token}"),
            narrow: Some(Narrow {
                read_model: "companies",
                seed_path: "listing/list-company",
                seed_body: |i| directory_row(i, false),
                probes: || company_probes(false),
                queries: directory_queries,
                total_query: "listing/find-companies?pageSize=1",
            }),
        }),
        "search" => Some(Plan {
            app: "search",
            create_path: "listing/list-company",
            create_label: "listed",
            create_body: |i| {
                json!({ "slug": format!("conform-{i}"), "name": format!("Conform Firma {i} GmbH"), "city": "Altrup", "district": "ML", "branchCodes": ["25.62"],
                    "branchTitles": ["Mechanik"], "description": "Drehteile und Baugruppen", "lat": 51.2986, "lng": -12.3269, "listedOn": "2026-01-01" })
            },
            create_token: |b| b["slug"].as_str().unwrap_or("").to_string(),
            rename_path: "listing/rename-company",
            rename_label: "renamed",
            rename_field: "name",
            total_query: "listing/find-companies?pageSize=1",
            read: Read::Scan("listing/find-companies?sort=name"),
            narrow: Some(Narrow {
                read_model: "companies",
                seed_path: "listing/list-company",
                seed_body: |i| directory_row(i, true),
                probes: || company_probes(true),
                queries: search_queries,
                total_query: "listing/find-companies?pageSize=1",
            }),
        }),
        "library" => Some(Plan {
            app: "library",
            create_path: "members/register-reader",
            create_label: "reader-registered",
            create_body: |i| json!({ "name": format!("Leserin {i}"), "email": format!("conform.reader{i}@example.org") }),
            create_token: |b| b["email"].as_str().unwrap_or("").to_string(),
            rename_path: "",
            rename_label: "",
            rename_field: "",
            total_query: "members/list-readers?pageSize=1",
            read: Read::One("members/list-readers?pageSize=1"),
            narrow: Some(Narrow {
                read_model: "catalog",
                seed_path: "circulation/add-copy",
                seed_body: copy_row,
                probes: copy_probes,
                queries: catalog_queries,
                total_query: "circulation/search-catalog?pageSize=1",
            }),
        }),
        _ => None,
    }
}

// ---- seed data: realistic rows from the bench's own master data, plus a few probes

const WORDS: &[&str] = &[
    "Abend", "Brücke", "Fluss", "Garten", "Haus", "Insel", "Jahr", "Kind", "Licht", "Meer", "Nacht", "Ort", "Reise", "Sommer", "Stadt", "Tag", "Wald", "Weg", "Welt", "Winter", "Zeit", "Berg",
    "Feuer", "Stern", "Spur", "Stimme", "Traum", "Wind", "Wolke", "Zug",
];
const ADJ: &[&str] = &[
    "Das stille",
    "Der lange",
    "Die dunkle",
    "Das letzte",
    "Der weite",
    "Die kleine",
    "Das helle",
    "Der alte",
    "Die neue",
    "Das ferne",
];
const GENRES: &[&str] = &["Roman", "Krimi", "Sachbuch", "Jugendbuch", "Thriller", "Lyrik"];
const SUBJECTS: &[&str] = &["Geschichte", "Familie", "Natur", "Reisen", "Technik", "Kunst", "Musik", "Politik", "Sport", "Medizin"];
const BRANCHES: &[(&str, f64, f64)] = &[("Zentralbibliothek", 51.9618, -12.3704), ("Kinderhaus", 51.9932, -12.3961), ("Hiltrup", 51.9036, -12.3582)];

fn pick<T: Copy>(xs: &[T], i: usize, salt: u64) -> T {
    xs[(fnv(&format!("{i}-{salt}")) % xs.len() as u64) as usize]
}

fn copy_row(i: usize) -> Value {
    let (branch, lat, lng) = pick(BRANCHES, i, 1);
    let last = pick(crate::data::LAST_NAMES, i, 2);
    let first = pick(crate::data::FIRST_NAMES, i, 3);
    json!({
        "titleId": format!("seed-title-{i}"), "title": format!("{} {}", pick(ADJ, i, 4), pick(WORDS, i, 5)), "authors": format!("{first} {last}"),
        "subjects": [pick(SUBJECTS, i, 6), pick(SUBJECTS, i, 7)], "genre": pick(GENRES, i, 8), "branch": branch, "lat": lat, "lng": lng,
        "inventoryNumber": format!("SEED-{i:06}"), "shelfMark": last.chars().take(4).collect::<String>(),
    })
}

/// Rare words: one in one copy, one in five, one in three (all at the Zentralbibliothek).
fn copy_probes() -> Vec<Value> {
    let mut out = Vec::new();
    let mut probe = |i: usize, title: &str, genre: &str| {
        let mut r = copy_row(900_000 + i);
        r["title"] = json!(title);
        r["genre"] = json!(genre);
        r["branch"] = json!("Zentralbibliothek");
        r["lat"] = json!(51.9618);
        r["lng"] = json!(-12.3704);
        out.push(r);
    };
    probe(0, "Quarzfeldspat", "Sachbuch");
    for k in 0..5 {
        probe(
            1 + k,
            &format!("Wolkenbruchstein {}", ["Eins", "Zwei", "Drei", "Vier", "Fünf"][k]),
            if k < 2 { "Roman" } else { "Lyrik" },
        );
    }
    for k in 0..3 {
        probe(10 + k, &format!("Tiefseeorgel {}", ["Nord", "Süd", "Ost"][k]), "Krimi");
    }
    out
}

fn catalog_queries() -> Vec<(String, u64)> {
    vec![
        ("circulation/search-catalog?q=quarzfeldspat".into(), 1),
        ("circulation/search-catalog?q=wolkenbruchstein".into(), 5),
        ("circulation/search-catalog?q=wolkenbruchstein&genres=Roman".into(), 2),
        ("circulation/search-catalog?q=tiefseeorgel&sort=distance,title&near=51.9566,-12.3647".into(), 3),
        ("circulation/search-catalog?q=tiefseeorgel&status=available".into(), 3),
    ]
}

/// The bench's own company population (6,000 companies), built once.
fn companies() -> &'static Vec<crate::apps::companies::Company> {
    static POP: std::sync::OnceLock<Vec<crate::apps::companies::Company>> = std::sync::OnceLock::new();
    POP.get_or_init(|| crate::apps::companies::population(0.3, 1).0)
}

fn directory_row(i: usize, search: bool) -> Value {
    let companies = companies();
    let c = &companies[i % companies.len()];
    let mut row = json!({
        "slug": format!("{}-s{i}", c.slug), "name": c.name, "district": c.place.district,
        "branchCodes": c.branches.iter().map(|b| b.code).collect::<Vec<_>>(), "listedOn": c.listed_on,
    });
    if search {
        row["city"] = json!(c.place.town);
        row["branchTitles"] = json!(c.branches.iter().map(|b| b.title).collect::<Vec<_>>());
        row["description"] = json!(c.description);
        row["lat"] = json!(c.lat);
        row["lng"] = json!(c.lng);
    }
    row
}

/// One company with a rare name word, four with a rare description word, three in a district and
/// two with a branch code nobody else has.
fn company_probes(search: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let mut probe = |i: usize, name: &str, desc: &str, district: &str, code: &str| {
        let mut r = directory_row(i, search);
        r["slug"] = json!(format!("probe-{i}"));
        r["name"] = json!(name);
        r["district"] = json!(district);
        r["branchCodes"] = json!([code]);
        if search {
            r["description"] = json!(desc);
            r["branchTitles"] = json!(["Prüftechnik"]);
        }
        out.push(r);
    };
    probe(1, "Zyklotronik Quarzfeldspat GmbH", "Prüfstände", "ML", "25.62");
    for k in 0..4 {
        probe(2 + k, &format!("Probe Werk {k} GmbH"), "Wolkenbruchstein und Drehteile", "ML", "25.62");
    }
    for k in 0..3 {
        probe(6 + k, &format!("Kreisprobe {k} KG"), "Drehteile", "XX", "25.62");
    }
    for k in 0..2 {
        probe(9 + k, &format!("Codeprobe {k} AG"), "Drehteile", "ML", "99.99");
    }
    out
}

fn directory_queries() -> Vec<(String, u64)> {
    vec![
        ("listing/get-company-by-slug?slug=probe-1".into(), 1),
        ("listing/get-company-by-slug?slug=probe-3".into(), 1),
        ("listing/get-company-by-slug?slug=probe-7".into(), 1),
        ("listing/find-companies?districts=XX".into(), 3),
        ("listing/find-companies?branch=99.99".into(), 2),
    ]
}

fn search_queries() -> Vec<(String, u64)> {
    vec![
        ("listing/find-companies?q=zyklotronik".into(), 1),
        ("listing/find-companies?q=quarzfeldspat".into(), 1),
        ("listing/find-companies?q=wolkenbruchstein".into(), 4),
        ("listing/find-companies?q=wolkenbruchstein&districts=ML".into(), 4),
        ("listing/find-companies?q=wolkenbruchstein&sort=distance&near=51.2986,-12.3269".into(), 4),
    ]
}

// ---------------------------------------------------------------- check 1: concurrent writers

struct Ledger {
    problems: Vec<String>,
    info: Vec<String>,
}

impl Ledger {
    fn bad(&mut self, s: String) {
        if self.problems.len() < 200 {
            self.problems.push(s);
        }
    }
    /// Every answer: no 5xx, no missing answer.
    fn answers(&mut self, what: &str, sent: &[Sent]) {
        for s in sent.iter().filter(|s| s.broken()) {
            self.bad(format!("{what}: POST {} answered {}: {}", s.path, s.status, s.raw));
        }
    }
    /// An accepted command's event is in the log exactly once; a refused one's not at all.
    fn exactly_once(&mut self, feed: &Feed, what: &str, label: &str, sent: &[Sent], token: impl Fn(&Sent) -> String, agg: impl Fn(&Sent) -> Option<String>) {
        for s in sent {
            let t = token(s);
            let a = agg(s);
            let n = feed.count(label, |e| has_string(&e.payload, &t) && a.as_ref().is_none_or(|x| &e.agg_id == x));
            if s.ok() && n != 1 {
                self.bad(format!("{what}: accepted {} ({t}) has {n} {label} events, expected 1", s.path));
            } else if !s.ok() && !s.broken() && n != 0 {
                self.bad(format!("{what}: refused {} ({t}, {}) still has {n} {label} events", s.path, s.status));
            }
        }
    }
}

fn token_of(field: &'static str) -> impl Fn(&Sent) -> String {
    move |s: &Sent| s.body.get(field).and_then(Value::as_str).unwrap_or("").to_string()
}

async fn concurrency(api: &Arc<Api>, p: &Plan, mock: Option<&mock::Shared>) -> Outcome {
    let feed = Arc::new(Mutex::new(Feed::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let poller = spawn_feed(api.clone(), feed.clone(), stop.clone());
    let mut l = Ledger {
        problems: Vec::new(),
        info: Vec::new(),
    };
    if p.app == "library" {
        library_concurrency(api, &feed, &mut l, mock).await;
    } else {
        rename_concurrency(api, p, &feed, &mut l).await;
    }
    stop.store(true, Ordering::Relaxed);
    let _ = poller.await;
    let f = feed.lock().unwrap();
    for x in f.late.iter().take(10) {
        l.bad(format!("feed order: {x}"));
    }
    if f.late.len() > 10 {
        l.bad(format!("feed order: {} events in all appeared behind an event already read", f.late.len()));
    }
    for x in f.vanished.iter().take(5) {
        l.bad(format!("event window: {x}"));
    }
    for x in f.overflow.iter().take(5) {
        l.bad(format!("harness: the event window overflowed, the log is incomplete: {x}"));
    }
    if f.errors.len() > 5 {
        l.bad(format!("_dev/events failed {} of {} polls, e.g. {}", f.errors.len(), f.polls, f.errors[0]));
    }
    playheads(&f, &mut l);
    l.info.push(format!("{} events stitched from {} polls of _dev/events", f.log.len(), f.polls));
    verdict(l.problems, l.info)
}

/// Per subject, the playheads the store reports (Postgres targets) run 1, 2, 3 without a gap.
fn playheads(f: &Feed, l: &mut Ledger) {
    let mut by: BTreeMap<&str, Vec<i64>> = BTreeMap::new();
    for e in &f.log {
        if let Some(p) = e.playhead {
            by.entry(&e.agg_id).or_default().push(p);
        }
    }
    let mut checked = 0;
    for (agg, mut ps) in by {
        checked += 1;
        ps.sort();
        let first = ps[0];
        let gap = ps.windows(2).any(|w| w[1] != w[0] + 1);
        if gap || !(first == 0 || first == 1) {
            l.bad(format!("playheads of {agg} are not contiguous: {:?}", ps.iter().take(20).collect::<Vec<_>>()));
        }
    }
    l.info.push(if checked > 0 {
        format!("playheads contiguous on {checked} subjects")
    } else {
        "no playheads reported (EventSourcingDB store)".into()
    });
}

async fn rename_concurrency(api: &Arc<Api>, p: &Plan, feed: &Arc<Mutex<Feed>>, l: &mut Ledger) {
    let mut created: Vec<Sent> = Vec::new();
    // Fresh subjects: 8 rounds of 24 creates, 16 in flight, each round fits the 50-row window.
    for round in 0..8 {
        let cmds: Vec<(String, Value)> = (0..24).map(|k| (p.create_path.to_string(), (p.create_body)(round * 24 + k))).collect();
        let sent = fire_all(api, cmds).await;
        l.answers("create", &sent);
        created.extend(sent);
        let want = created.iter().filter(|s| s.ok()).count();
        settle(feed, Duration::from_secs(30), |f| f.log.len() >= want).await;
    }
    let ok: Vec<&Sent> = created.iter().filter(|s| s.ok() && s.id.is_some()).collect();
    if ok.len() != created.len() {
        l.bad(format!(
            "{} of {} creates on fresh subjects were not accepted, e.g. {} {}",
            created.len() - ok.len(),
            created.len(),
            created.iter().find(|s| !s.ok()).map(|s| s.status).unwrap_or(0),
            created.iter().find(|s| !s.ok()).map(|s| s.raw.as_str()).unwrap_or("")
        ));
    }
    // Shared subjects: 4 subjects, 4 rounds of 8 renames each, all 32 of a round at once.
    let shared: Vec<String> = ok.iter().take(4).filter_map(|s| s.id.clone()).collect();
    let mut renames: Vec<Sent> = Vec::new();
    for round in 0..4 {
        let mut cmds = Vec::new();
        for k in 0..8 {
            for (si, id) in shared.iter().enumerate() {
                cmds.push((p.rename_path.to_string(), json!({ "id": id, p.rename_field: format!("Conform rename {si}-{round}-{k}") })));
            }
        }
        let sent = fire_all(api, cmds).await;
        l.answers("rename", &sent);
        renames.extend(sent);
        let want = created.iter().chain(renames.iter()).filter(|s| s.ok()).count();
        settle(feed, Duration::from_secs(30), |f| f.log.len() >= want).await;
    }
    let accepted = renames.iter().filter(|s| s.ok()).count();
    l.info.push(format!(
        "{} creates and {} renames sent ({} renames accepted, the rest lost their optimistic lock 15 times)",
        created.len(),
        renames.len(),
        accepted
    ));
    if accepted == 0 {
        l.bad("no rename on a shared subject was accepted".into());
    }
    {
        let f = feed.lock().unwrap();
        l.exactly_once(&f, "create", p.create_label, &created, |s| (p.create_token)(&s.body), |s| s.id.clone());
        l.exactly_once(&f, "rename", p.rename_label, &renames, token_of(p.rename_field), |s| {
            s.body.get("id").and_then(Value::as_str).map(String::from)
        });
    }
    // The read side converges to what the log implies: the last event of each subject wins.
    let expect: Vec<(String, String, String)> = {
        let f = feed.lock().unwrap();
        ok.iter()
            .filter_map(|s| {
                let id = s.id.clone()?;
                let mut evs: Vec<&Ev> = f.log.iter().filter(|e| e.agg_id == id).collect();
                if evs.iter().all(|e| e.playhead.is_some()) {
                    evs.sort_by_key(|e| e.playhead);
                }
                let last = evs.last()?;
                let field = p.rename_field;
                let v = last
                    .payload
                    .get(field)
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| s.body.get(field).and_then(Value::as_str).unwrap_or("").to_string());
                Some((id, (p.create_token)(&s.body), v))
            })
            .collect()
    };
    read_converges(api, p, &expect, ok.len() as u64, l).await;
}

async fn read_converges(api: &Arc<Api>, p: &Plan, expect: &[(String, String, String)], total: u64, l: &mut Ledger) {
    let start = Instant::now();
    let mut last_problems = Vec::new();
    while start.elapsed() < Duration::from_secs(60) {
        let mut problems = Vec::new();
        match api.get(p.total_query).await {
            Ok(a) if a.status == 200 => {
                let t = a.body.get("total").and_then(Value::as_u64);
                if t != Some(total) {
                    problems.push(format!("{} total {t:?}, expected {total}", p.total_query));
                }
            }
            Ok(a) => problems.push(format!("{} answered {}", p.total_query, a.status)),
            Err(e) => problems.push(format!("{}: {e}", p.total_query)),
        }
        let rows: HashMap<String, Value> = match &p.read {
            Read::Scan(q) => match api.scan(q, 50).await {
                Ok((rows, _)) => rows.into_iter().filter_map(|r| Some((r.get("id")?.as_str()?.to_string(), r))).collect(),
                Err(e) => {
                    problems.push(format!("{q}: {e}"));
                    HashMap::new()
                }
            },
            Read::One(_) => HashMap::new(),
        };
        for (id, token, want) in expect {
            let row = match &p.read {
                Read::Scan(_) => rows.get(id).cloned(),
                Read::One(q) => match api.get(&q.replace("{id}", id).replace("{token}", token)).await {
                    Ok(a) if a.status == 200 => items(&a.body).into_iter().next(),
                    _ => None,
                },
            };
            match row {
                None => problems.push(format!("row {id} missing on the read side")),
                Some(r) if r.get(p.rename_field).and_then(Value::as_str) != Some(want.as_str()) => problems.push(format!(
                    "row {id}: {} is {}, the last event says {want}",
                    p.rename_field,
                    r.get(p.rename_field).cloned().unwrap_or(Value::Null)
                )),
                _ => {}
            }
        }
        if problems.is_empty() {
            l.info.push(format!("read side matched the log after {:.1} s", start.elapsed().as_secs_f64()));
            return;
        }
        last_problems = problems;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    for x in last_problems.into_iter().take(10) {
        l.bad(format!("read side after 60 s: {x}"));
    }
}

/// Polls a query until `rows` has `n` items (or the timeout ends); returns the rows.
async fn wait_rows(api: &Api, q: &str, n: usize, timeout: Duration) -> Vec<Value> {
    let start = Instant::now();
    let mut rows = Vec::new();
    while start.elapsed() < timeout {
        if let Ok(a) = api.get(q).await {
            if a.status == 200 {
                rows = items(&a.body);
                if rows.len() >= n {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    rows
}

async fn library_concurrency(api: &Arc<Api>, feed: &Arc<Mutex<Feed>>, l: &mut Ledger, mock: Option<&mock::Shared>) {
    fn ok_count(xs: &[&Vec<Sent>]) -> usize {
        xs.iter().map(|s| s.iter().filter(|x| x.ok()).count()).sum()
    }
    // ---- fresh subjects: 20 readers with cards, 40 copies, 2 titles (each stocks a first copy)
    let readers = fire_all(
        api,
        (0..20)
            .map(|i| {
                (
                    "members/register-reader".to_string(),
                    json!({ "name": format!("Leserin {i}"), "email": format!("conform.reader{i}@example.org") }),
                )
            })
            .collect(),
    )
    .await;
    l.answers("register-reader", &readers);
    settle(feed, Duration::from_secs(30), |f| f.log.len() >= ok_count(&[&readers])).await;
    let reader_ids: Vec<String> = readers.iter().filter_map(|s| s.id.clone()).collect();
    let cards = fire_all(
        api,
        reader_ids
            .iter()
            .enumerate()
            .map(|(i, id)| ("members/issue-card".to_string(), json!({ "id": id, "cardNumber": format!("CF-{i:04}"), "validUntil": "2030-12-31" })))
            .collect(),
    )
    .await;
    l.answers("issue-card", &cards);
    settle(feed, Duration::from_secs(30), |f| f.log.len() >= ok_count(&[&readers, &cards])).await;
    // Same e-mail address, 16 at once, three times: the boundary lets exactly one through.
    let mut races = Vec::new();
    for e in 0..3 {
        for k in 0..16 {
            races.push((
                "members/register-reader".to_string(),
                json!({ "name": format!("Racer {e}-{k}"), "email": format!("conform.race{e}@example.org") }),
            ));
        }
    }
    let email_race = fire_all(api, races).await;
    l.answers("register-reader race", &email_race);
    settle(feed, Duration::from_secs(30), |f| f.log.len() >= ok_count(&[&readers, &cards, &email_race])).await;
    let mut copies = Vec::new();
    for round in 0..2 {
        let sent = fire_all(api, (0..20).map(|k| ("circulation/add-copy".to_string(), conform_copy(round * 20 + k))).collect()).await;
        l.answers("add-copy", &sent);
        copies.extend(sent);
        settle(feed, Duration::from_secs(30), |f| f.log.len() >= ok_count(&[&readers, &cards, &email_race, &copies])).await;
    }
    let titles = fire_all(api, (0..2).map(|k| ("cataloging/catalog-title".to_string(), conform_title(k))).collect()).await;
    l.answers("catalog-title", &titles);
    settle(feed, Duration::from_secs(30), |f| {
        f.count("copy-added", |e| has_string(&e.payload, "CF-TITLE-INV-0") || has_string(&e.payload, "CF-TITLE-INV-1")) >= 2
    })
    .await;
    let copy_ids: Vec<String> = copies.iter().filter_map(|s| s.id.clone()).collect();
    if reader_ids.len() < 20 || copy_ids.len() < 40 {
        l.bad(format!("fresh creates refused: {} of 20 readers, {} of 40 copies accepted", reader_ids.len(), copy_ids.len()));
        return;
    }
    // ---- one copy, 16 check-outs at once, three times: exactly one wins and opens one loan
    let mut cmds = Vec::new();
    for (c, copy) in copy_ids.iter().take(3).enumerate() {
        for k in 0..16 {
            cmds.push((
                "circulation/check-out-copy".to_string(),
                json!({ "id": copy, "readerId": reader_ids[10 + (k % 10)], "email": format!("conform.co{c}-{k}@example.org"), "dueAt": "2099-03-01T17:00:00Z", "remindAt": "2099-02-26T08:00:00Z" }),
            ));
        }
    }
    let checkout_race = fire_all(api, cmds).await;
    l.answers("check-out race", &checkout_race);
    settle(feed, Duration::from_secs(45), |f| f.count("loan-opened", |_| true) >= 3).await;
    let mut loan_ids = Vec::new();
    for copy in copy_ids.iter().take(3) {
        let rows = wait_rows(api, &format!("circulation/list-loans?copyId={copy}"), 1, Duration::from_secs(30)).await;
        match rows.first().and_then(|r| r.get("id")).and_then(Value::as_str) {
            Some(id) => loan_ids.push(id.to_string()),
            None => l.bad(format!("the loan of copy {copy} never showed in list-loans")),
        }
    }
    // ---- one loan, 16 renewals at once, three times: the boundary admits at most two
    let mut cmds = Vec::new();
    for (li, id) in loan_ids.iter().enumerate() {
        for k in 0..16 {
            cmds.push((
                "circulation/renew-loan".to_string(),
                json!({ "id": id, "dueAt": format!("2099-0{}-{:02}T17:00:00.000Z", 4 + li, k + 1), "remindAt": format!("2099-0{}-01T08:00:00Z", 4 + li) }),
            ));
        }
    }
    let renew_race = fire_all(api, cmds).await;
    l.answers("renew race", &renew_race);
    settle(feed, Duration::from_secs(30), |_| true).await;
    // ---- the process manager: overdue loans of carded readers, four at a time
    let mut overdue = Vec::new();
    for half in 0..2 {
        let cmds: Vec<(String, Value)> = (0..4)
            .map(|k| {
                let i = half * 4 + k;
                ("circulation/check-out-copy".to_string(), json!({ "id": copy_ids[10 + i], "readerId": reader_ids[i], "email": format!("conform.reader{i}@example.org"), "dueAt": "2026-01-08T17:00:00Z", "remindAt": "2026-01-05T08:00:00Z" }))
            })
            .collect();
        let sent = fire_all(api, cmds).await;
        l.answers("overdue check-out", &sent);
        let n = (half + 1) * 4;
        let ids: Vec<String> = reader_ids[..n].to_vec();
        settle(feed, Duration::from_secs(120), move |f| f.count("reader-blocked", |e| ids.contains(&e.agg_id)) >= n).await;
        overdue.extend(sent);
    }
    // ---- reactions under contention: readers 8 and 9 each get two overdue loans at once, so two
    // fines block one reader, and every new loan gets 16 place-holds racing the process manager.
    let dbl_copies: Vec<String> = copy_ids[20..24].to_vec();
    let watch_stop = Arc::new(AtomicBool::new(false));
    let holder = {
        let (api, feed, stop, copies) = (api.clone(), feed.clone(), watch_stop.clone(), dbl_copies.clone());
        tokio::spawn(async move {
            let mut done: HashSet<String> = HashSet::new();
            let mut sent = Vec::new();
            while !stop.load(Ordering::Relaxed) && done.len() < copies.len() {
                let fresh: Vec<String> = {
                    let f = feed.lock().unwrap();
                    f.log.iter().filter(|e| label_is(&e.label, "loan-opened") && copies.iter().any(|c| has_string(&e.payload, c)) && !done.contains(&e.agg_id)).map(|e| e.agg_id.clone()).collect()
                };
                for loan in fresh {
                    done.insert(loan.clone());
                    let cmds = (0..16).map(|k| ("circulation/place-hold".to_string(), json!({ "id": loan, "heldFor": format!("conform-hold-{k}") }))).collect();
                    sent.extend(burst(&api, cmds).await);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            sent
        })
    };
    let dbl_cmds: Vec<(String, Value)> = (0..4)
        .map(|j| ("circulation/check-out-copy".to_string(), json!({ "id": dbl_copies[j], "readerId": reader_ids[8 + j / 2], "email": format!("conform.dbl{j}@example.org"), "dueAt": "2026-01-08T17:00:00Z", "remindAt": "2026-01-05T08:00:00Z" })))
        .collect();
    let double = fire_all(api, dbl_cmds).await;
    l.answers("double overdue check-out", &double);
    {
        let dbl = dbl_copies.clone();
        settle(feed, Duration::from_secs(120), move |f| {
            let loans: Vec<String> = f.log.iter().filter(|e| label_is(&e.label, "loan-opened") && dbl.iter().any(|c| has_string(&e.payload, c))).map(|e| e.agg_id.clone()).collect();
            loans.len() == 4 && loans.iter().all(|loan| f.count("fine-charged", |e| has_string(&e.payload, loan)) >= 1)
        })
        .await;
    }
    watch_stop.store(true, Ordering::Relaxed);
    let holds = holder.await.unwrap_or_default();
    l.answers("place-hold burst", &holds);
    // Extra quiet time, so a second dispatch has the chance to show.
    tokio::time::sleep(Duration::from_secs(3)).await;
    settle(feed, Duration::from_secs(30), |_| true).await;

    // ---- the ledger
    let (overdue_loans, checkouts_ok) = {
        let f = feed.lock().unwrap();
        let by_body_id = |s: &Sent| s.body.get("id").and_then(Value::as_str).map(String::from);
        l.exactly_once(&f, "register-reader", "reader-registered", &readers, token_of("email"), |s| s.id.clone());
        l.exactly_once(&f, "issue-card", "card-issued", &cards, token_of("cardNumber"), by_body_id);
        l.exactly_once(&f, "add-copy", "copy-added", &copies, token_of("inventoryNumber"), |s| s.id.clone());
        for e in 0..3 {
            let email = format!("conform.race{e}@example.org");
            let won = email_race.iter().filter(|s| s.ok() && s.body["email"] == email).count();
            let evs = f.count("reader-registered", |x| has_string(&x.payload, &email));
            if won != 1 || evs != 1 {
                l.bad(format!("same e-mail race {email}: {won} registrations accepted, {evs} reader-registered events, expected 1 and 1"));
            }
        }
        l.exactly_once(&f, "register-reader race", "reader-registered", &email_race, token_of("name"), |s| s.id.clone());
        for (c, copy) in copy_ids.iter().take(3).enumerate() {
            let won = checkout_race.iter().filter(|s| s.ok() && s.body["id"] == *copy).count();
            let evs = f.count("copy-checked-out", |x| &x.agg_id == copy);
            let loans = f.count("loan-opened", |x| has_string(&x.payload, copy));
            if won != 1 || evs != 1 || loans != 1 {
                l.bad(format!(
                    "check-out race on copy {c}: {won} accepted, {evs} copy-checked-out, {loans} loan-opened events, expected 1, 1 and 1"
                ));
            }
        }
        l.exactly_once(&f, "check-out race", "copy-checked-out", &checkout_race, token_of("email"), by_body_id);
        for (li, loan) in loan_ids.iter().enumerate() {
            let won = renew_race.iter().filter(|s| s.ok() && s.body["id"] == *loan).count();
            let evs = f.count("loan-renewed", |x| &x.agg_id == loan);
            if !(1..=2).contains(&won) || evs != won {
                l.bad(format!(
                    "renew race on loan {li}: {won} renewals accepted, {evs} loan-renewed events, expected 1 or 2 accepted and as many events"
                ));
            }
        }
        l.exactly_once(&f, "renew race", "loan-renewed", &renew_race, token_of("dueAt"), by_body_id);
        let mut overdue_loans = Vec::new();
        for (i, s) in overdue.iter().enumerate() {
            let copy = s.body["id"].as_str().unwrap_or("").to_string();
            let opened: Vec<&Ev> = f.log.iter().filter(|e| label_is(&e.label, "loan-opened") && has_string(&e.payload, &copy)).collect();
            if !s.ok() || opened.len() != 1 {
                l.bad(format!("overdue loan {i}: check-out answered {}, {} loan-opened events", s.status, opened.len()));
                continue;
            }
            let loan = opened[0].agg_id.clone();
            let reader = &reader_ids[i];
            let counts = [
                ("borrower-reminded", f.count("borrower-reminded", |e| e.agg_id == loan)),
                ("loan-overdue", f.count("loan-overdue", |e| e.agg_id == loan)),
                ("fine-charged", f.count("fine-charged", |e| has_string(&e.payload, &loan))),
                ("reader-blocked", f.count("reader-blocked", |e| &e.agg_id == reader)),
            ];
            for (what, n) in counts {
                if n != 1 {
                    l.bad(format!("process manager, overdue loan {i}: {n} {what} events, expected exactly 1"));
                }
            }
            overdue_loans.push((loan, reader.clone(), copy));
        }
        // Reactions under contention: every loan reminded, overdue and fined once, each reader blocked once.
        let mut dbl_loans = Vec::new();
        for (j, s) in double.iter().enumerate() {
            let copy = s.body["id"].as_str().unwrap_or("").to_string();
            let opened: Vec<&Ev> = f.log.iter().filter(|e| label_is(&e.label, "loan-opened") && has_string(&e.payload, &copy)).collect();
            if !s.ok() || opened.len() != 1 {
                l.bad(format!("double overdue loan {j}: check-out answered {}, {} loan-opened events", s.status, opened.len()));
                continue;
            }
            let loan = opened[0].agg_id.clone();
            for (what, n) in [
                ("borrower-reminded", f.count("borrower-reminded", |e| e.agg_id == loan)),
                ("loan-overdue", f.count("loan-overdue", |e| e.agg_id == loan)),
                ("fine-charged", f.count("fine-charged", |e| has_string(&e.payload, &loan))),
                ("hold-placed", f.count("hold-placed", |e| e.agg_id == loan)),
            ] {
                if n != 1 {
                    l.bad(format!("reactions under contention, loan {j} (16 place-holds racing): {n} {what} events, expected exactly 1"));
                }
            }
            dbl_loans.push(loan);
        }
        for r in &reader_ids[8..10] {
            let n = f.count("reader-blocked", |e| &e.agg_id == r);
            if n != 1 {
                l.bad(format!("reactions under contention: reader {r} with two fines at once has {n} reader-blocked events, expected exactly 1"));
            }
        }
        l.info.push(format!(
            "reactions under contention: {} double overdue loans, {} place-holds ({} accepted)",
            dbl_loans.len(),
            holds.len(),
            holds.iter().filter(|s| s.ok()).count()
        ));
        // The policy that stocks a title's first copy ran exactly once per title.
        for k in 0..2 {
            let inv = format!("CF-TITLE-INV-{k}");
            let n = f.count("copy-added", |e| has_string(&e.payload, &inv));
            if n != 1 {
                l.bad(format!("policy stock-first-copy: {n} copy-added events for title {k}, expected exactly 1"));
            }
        }
        let checkouts_ok = checkout_race.iter().filter(|s| s.ok()).count() + overdue.iter().filter(|s| s.ok()).count() + double.iter().filter(|s| s.ok()).count();
        (overdue_loans, checkouts_ok)
    };
    // The reminder mail: one delivered call per overdue loan (the mock never fails here).
    if let Some(m) = mock {
        let start = Instant::now();
        let emails: Vec<String> = (0..8).map(|i| format!("conform.reader{i}@example.org")).chain((0..4).map(|j| format!("conform.dbl{j}@example.org"))).collect();
        while start.elapsed() < Duration::from_secs(60) && !emails.iter().all(|e| m.lock().unwrap().hits.contains_key(e)) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let hits = m.lock().unwrap().hits.clone();
        for e in &emails {
            let n = hits.get(e).copied().unwrap_or(0);
            if n != 1 {
                l.bad(format!("outbound: {n} reminder mails delivered to {e}, expected exactly 1"));
            }
        }
    } else {
        l.bad("harness: library needs the outbound mock, none is running".into());
    }
    // ---- the read side converges to the log
    let start = Instant::now();
    let mut last = Vec::new();
    while start.elapsed() < Duration::from_secs(60) {
        let mut p = Vec::new();
        let total = |q: String| async move { api.get(&q).await.ok().filter(|a| a.status == 200).and_then(|a| a.body.get("total").and_then(Value::as_u64)) };
        let readers_total = 20 + email_race.iter().filter(|s| s.ok()).count() as u64;
        if total("members/list-readers?pageSize=1".into()).await != Some(readers_total) {
            p.push(format!("list-readers total is not {readers_total}"));
        }
        if total("members/list-readers?status=blocked&pageSize=1".into()).await != Some(10) {
            p.push("list-readers?status=blocked total is not 10".into());
        }
        for r in &reader_ids[8..10] {
            if total(format!("fines/list-fines?readerId={r}")).await != Some(2) {
                p.push(format!("list-fines?readerId={r} does not hold the two fines of its two overdue loans"));
            }
        }
        let copies_total = (copy_ids.len() + 2) as u64;
        if total("circulation/search-catalog?pageSize=1".into()).await != Some(copies_total) {
            p.push(format!("search-catalog total is not {copies_total}"));
        }
        if total("circulation/search-catalog?status=on-loan&pageSize=1".into()).await != Some(checkouts_ok as u64) {
            p.push(format!("search-catalog?status=on-loan total is not {checkouts_ok}"));
        }
        for copy in copy_ids.iter().take(3) {
            if total(format!("circulation/list-loans?copyId={copy}&pageSize=1")).await != Some(1) {
                p.push(format!("list-loans?copyId={copy} does not hold exactly one loan"));
            }
        }
        for (loan, reader, _) in &overdue_loans {
            if total(format!("fines/list-fines?readerId={reader}")).await != Some(1) {
                p.push(format!("list-fines?readerId={reader} does not hold exactly one fine (loan {loan})"));
            }
        }
        if p.is_empty() {
            l.info.push(format!("read side matched the log after {:.1} s", start.elapsed().as_secs_f64()));
            break;
        }
        last = p;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if start.elapsed() >= Duration::from_secs(60) {
        for x in last.into_iter().take(10) {
            l.bad(format!("read side after 60 s: {x}"));
        }
    }
    let sent = readers.len() + cards.len() + email_race.len() + copies.len() + titles.len() + checkout_race.len() + renew_race.len() + overdue.len() + double.len();
    l.info.push(format!(
        "{sent} commands: same-email race {} accepted of 48, check-out race {} of 48, renew race {} of 48, {} overdue loans",
        email_race.iter().filter(|s| s.ok()).count(),
        checkout_race.iter().filter(|s| s.ok()).count(),
        renew_race.iter().filter(|s| s.ok()).count(),
        overdue_loans.len()
    ));
}

fn conform_copy(i: usize) -> Value {
    let mut r = copy_row(800_000 + i);
    r["inventoryNumber"] = json!(format!("CF-INV-{i:04}"));
    r
}

fn conform_title(k: usize) -> Value {
    let c = copy_row(700_000 + k);
    json!({ "title": c["title"], "authors": c["authors"], "isbn": format!("978-3-00-00000{k}-0"), "genre": c["genre"], "year": 2020 + k as i64, "subjects": c["subjects"],
        "branch": c["branch"], "lat": c["lat"], "lng": c["lng"], "inventoryNumber": format!("CF-TITLE-INV-{k}"), "shelfMark": c["shelfMark"] })
}

// ---------------------------------------------------------------- stores

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Mongo,
    Postgres { user: String, db: String },
}

struct Stores {
    compose_dir: std::path::PathBuf,
    project: String,
    /// The store that holds the read models, and its compose service.
    read: Option<(String, Kind)>,
}

impl Stores {
    fn detect(st: &Stack) -> Result<Stores> {
        let doc: serde_yaml::Value = serde_yaml::from_slice(&std::fs::read(st.compose_dir.join("compose.bench.yaml"))?)?;
        let mut mongo = None;
        let mut pg = None;
        if let Some(svcs) = doc.get("services").and_then(|s| s.as_mapping()) {
            for (name, svc) in svcs {
                let name = name.as_str().unwrap_or("").to_string();
                let image = svc.get("image").and_then(|i| i.as_str()).unwrap_or("");
                if image.starts_with("mongo") {
                    mongo = Some(name);
                } else if image.starts_with("postgres") {
                    let env = |k: &str| match svc.get("environment") {
                        Some(serde_yaml::Value::Mapping(m)) => m.get(k).and_then(|v| v.as_str()).map(String::from),
                        Some(serde_yaml::Value::Sequence(l)) => l.iter().filter_map(|x| x.as_str()).find_map(|x| x.strip_prefix(&format!("{k}=")).map(String::from)),
                        _ => None,
                    };
                    let user = env("POSTGRES_USER").unwrap_or_else(|| "postgres".into());
                    let db = env("POSTGRES_DB").unwrap_or_else(|| user.clone());
                    pg = Some((name, Kind::Postgres { user, db }));
                }
            }
        }
        // Every generator keeps its read models in Mongo when the stack has one, else in Postgres.
        let read = mongo.map(|m| (m, Kind::Mongo)).or(pg);
        Ok(Stores {
            compose_dir: st.compose_dir.clone(),
            project: st.project.clone(),
            read,
        })
    }

    fn exec(&self, svc: &str, args: &[&str]) -> Result<String> {
        let out = Command::new("docker")
            .args(["compose", "-p", &self.project, "-f", "compose.bench.yaml", "exec", "-T", svc])
            .args(args)
            .current_dir(&self.compose_dir)
            .output()
            .context("docker compose exec")?;
        if !out.status.success() {
            bail!("exec in {svc} failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(400).collect::<String>());
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// The last `n` log lines of the stack that look like an error, as evidence.
    fn error_lines(&self, n: usize) -> Vec<String> {
        let Ok(out) = Command::new("docker").args(["compose", "-p", &self.project, "-f", "compose.bench.yaml", "logs", "--no-color", "--tail", "400"]).current_dir(&self.compose_dir).output() else { return vec![] };
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let hits: Vec<String> = text.lines().filter(|l| { let x = l.to_lowercase(); x.contains("error") || x.contains("exception") || x.contains("panic") || x.contains("traceback") }).map(|l| l.chars().take(300).collect()).collect();
        hits[hits.len().saturating_sub(n)..].to_vec()
    }

    fn mongo(&self, js: &str) -> Result<Value> {
        let Some((svc, Kind::Mongo)) = &self.read else { bail!("no mongo") };
        let out = self.exec(svc, &["mongosh", "--quiet", "--eval", js])?;
        let line = out
            .lines()
            .rev()
            .find(|l| l.trim_start().starts_with('[') || l.trim_start().starts_with('{'))
            .ok_or_else(|| anyhow!("mongosh printed no JSON: {}", out.chars().take(300).collect::<String>()))?;
        Ok(serde_json::from_str(line)?)
    }

    fn psql(&self, sql: &str) -> Result<Value> {
        let Some((svc, Kind::Postgres { user, db })) = &self.read else { bail!("no postgres") };
        let out = self.exec(svc, &["psql", "-U", user, "-d", db, "-At", "-c", &format!("SELECT coalesce(json_agg(t), '[]') FROM ({sql}) t")])?;
        Ok(serde_json::from_str(out.trim())?)
    }

    /// (container name, rows) of every Mongo collection or Postgres table.
    fn relations(&self) -> Result<Vec<(String, u64)>> {
        match &self.read {
            Some((_, Kind::Mongo)) => {
                let v = self.mongo(
                    "const out=[]; db.adminCommand({listDatabases:1}).databases.map(d=>d.name).filter(n=>!['admin','local','config'].includes(n)).forEach(n=>{const d=db.getSiblingDB(n); d.getCollectionNames().filter(c=>!c.startsWith('system.')).forEach(c=>out.push({name:n+'.'+c, rows:d.getCollection(c).estimatedDocumentCount()}))}); print(JSON.stringify(out))",
                )?;
                Ok(v.as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|r| (r["name"].as_str().unwrap_or("").to_string(), r["rows"].as_u64().unwrap_or(0)))
                    .collect())
            }
            Some((_, Kind::Postgres { .. })) => {
                let v = self.psql("SELECT schemaname || '.' || relname AS name, n_live_tup AS rows FROM pg_stat_user_tables")?;
                Ok(v.as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|r| (r["name"].as_str().unwrap_or("").to_string(), r["rows"].as_u64().unwrap_or(0)))
                    .collect())
            }
            None => bail!("no Mongo or Postgres service in the compose file"),
        }
    }
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase()
}

/// The collections or tables that belong to a read model: the exact name first, then a name that
/// ends with it, then one that contains it.
fn matching(names: &[(String, u64)], read_model: &str) -> Vec<(String, u64)> {
    let rm = norm(read_model);
    let local = |n: &str| norm(n.rsplit('.').next().unwrap_or(n));
    for tier in 0..3 {
        let hits: Vec<(String, u64)> = names
            .iter()
            .filter(|(n, _)| {
                let l = local(n);
                match tier {
                    0 => l == rm || l == format!("{rm}row") || l == format!("{rm}rows"),
                    1 => l.ends_with(&rm),
                    _ => l.contains(&rm) && !l.contains("word") && !l.contains("token"),
                }
            })
            .cloned()
            .collect();
        if !hits.is_empty() {
            return hits;
        }
    }
    Vec::new()
}

fn snake(f: &str) -> String {
    let mut out = String::new();
    for c in f.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------- check 2: search narrowing

async fn seed(api: &Arc<Api>, n: &Narrow, o: &Opts) -> (usize, usize, Vec<Sent>) {
    let probes = (n.probes)();
    let bodies: Arc<Vec<Value>> = Arc::new(probes.into_iter().chain((0..o.max_rows).map(n.seed_body)).collect());
    let next = Arc::new(AtomicUsize::new(0));
    let start = Instant::now();
    let min = o.min_rows;
    let budget = o.seed_budget;
    let bad = Arc::new(Mutex::new(Vec::new()));
    let okc = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..WRITERS {
        let (api, bodies, next, bad, okc) = (api.clone(), bodies.clone(), next.clone(), bad.clone(), okc.clone());
        let path = n.seed_path;
        handles.push(tokio::spawn(async move {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= bodies.len() || (i >= min && start.elapsed() >= budget) {
                    break;
                }
                let s = fire(&api, path, &bodies[i]).await;
                if s.ok() {
                    okc.fetch_add(1, Ordering::Relaxed);
                } else {
                    bad.lock().unwrap().push(s);
                }
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
    let sent = next.load(Ordering::Relaxed).min(bodies.len());
    let bad = bad.lock().unwrap().clone();
    (sent, okc.load(Ordering::Relaxed), bad)
}

async fn narrowing(api: &Arc<Api>, p: &Plan, stores: &Stores, o: &Opts) -> Outcome {
    let n = p.narrow.as_ref().unwrap();
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let t = Instant::now();
    let before = api.get(n.total_query).await.ok().and_then(|a| a.body.get("total").and_then(Value::as_u64)).unwrap_or(0);
    let (sent, ok, bad) = seed(api, n, o).await;
    info.push(format!("seeded {ok} of {sent} rows in {:.1} s ({} rows before)", t.elapsed().as_secs_f64(), before));
    for s in bad.iter().take(5) {
        problems.push(format!("seed: POST {} answered {}: {}", s.path, s.status, s.raw));
    }
    let want = before + ok as u64;
    let start = Instant::now();
    let mut total = None;
    while start.elapsed() < Duration::from_secs(240) {
        total = api.get(n.total_query).await.ok().filter(|a| a.status == 200).and_then(|a| a.body.get("total").and_then(Value::as_u64));
        if total == Some(want) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if total != Some(want) {
        problems.push(format!("the read side never caught up: {} total {total:?}, expected {want}", n.total_query));
        return verdict(problems, info);
    }
    info.push(format!("read side caught up {:.1} s after the last seed", start.elapsed().as_secs_f64()));
    let queries = (n.queries)();
    if queries.is_empty() {
        return verdict(problems, info);
    }
    let rels = match stores.relations() {
        Ok(r) => r,
        Err(e) => {
            problems.push(format!("store: {e:#}"));
            return verdict(problems, info);
        }
    };
    let cands = matching(&rels, n.read_model);
    // The row container is the candidate holding about as many rows as the read model does.
    let Some((rel, rows)) = cands.iter().min_by_key(|(_, r)| (*r as i64 - want as i64).abs()).cloned() else {
        problems.push(format!(
            "no collection or table for read model {} among {}",
            n.read_model,
            rels.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(", ")
        ));
        return verdict(problems, info);
    };
    let per_query = (rows / 50).max(50);
    info.push(format!("measured on {rel} ({rows} rows), bound {per_query} rows examined per query"));
    let measured = match &stores.read {
        Some((_, Kind::Mongo)) => measure_mongo(api, stores, &rel, &queries, &mut problems).await,
        Some((_, Kind::Postgres { .. })) => measure_pg(api, stores, &rel, &queries, &mut problems).await,
        None => Err(anyhow!("no store")),
    };
    match measured {
        Ok((examined, detail)) => {
            let bound = per_query * queries.len() as u64;
            info.push(format!("{} selective queries examined {examined} rows in all ({detail})", queries.len()));
            if examined > bound {
                problems.push(format!(
                    "{} selective queries examined {examined} rows of {rel}, bound {bound}: the search reads the whole read model ({detail})",
                    queries.len()
                ));
            }
        }
        Err(e) => problems.push(format!("store counters: {e:#}")),
    }
    verdict(problems, info)
}

async fn run_queries(api: &Api, queries: &[(String, u64)], problems: &mut Vec<String>) {
    for (q, min) in queries {
        match api.get(q).await {
            Ok(a) if a.status == 200 => {
                let found = a.body.get("total").and_then(Value::as_u64).unwrap_or(items(&a.body).len() as u64);
                if found < *min {
                    problems.push(format!("{q} found {found} rows, the probes put {min} there"));
                }
            }
            Ok(a) => problems.push(format!("{q} answered {}: {}", a.status, brief(&a.raw, 200))),
            Err(e) => problems.push(format!("{q}: {e}")),
        }
    }
}

async fn measure_mongo(api: &Api, stores: &Stores, rel: &str, queries: &[(String, u64)], problems: &mut Vec<String>) -> Result<(u64, String)> {
    let (db, coll) = rel.split_once('.').ok_or_else(|| anyhow!("bad collection name {rel}"))?;
    stores.mongo(&format!(
        "const d=db.getSiblingDB('{db}'); d.setProfilingLevel(0); d.system.profile.drop(); d.setProfilingLevel(2); print(JSON.stringify({{ok:1}}))"
    ))?;
    run_queries(api, queries, problems).await;
    let v = stores.mongo(&format!(
        "const d=db.getSiblingDB('{db}'); d.setProfilingLevel(0); const r=d.system.profile.find({{ns:'{db}.{coll}'}}).toArray(); print(JSON.stringify({{ops:r.length, docs:r.reduce((a,x)=>a+(x.docsExamined||0),0), keys:r.reduce((a,x)=>a+(x.keysExamined||0),0), collscans:r.filter(x=>(x.planSummary||'').includes('COLLSCAN')).length}}))"
    ))?;
    let docs = v["docs"].as_u64().unwrap_or(0);
    Ok((docs, format!("profiler: {} ops, {docs} docs and {} keys examined, {} COLLSCAN", v["ops"], v["keys"], v["collscans"])))
}

async fn measure_pg(api: &Api, stores: &Stores, rel: &str, queries: &[(String, u64)], problems: &mut Vec<String>) -> Result<(u64, String)> {
    let (schema, table) = rel.split_once('.').ok_or_else(|| anyhow!("bad table name {rel}"))?;
    let sql = format!(
        "SELECT seq_scan, seq_tup_read, coalesce(idx_scan,0) AS idx_scan, coalesce(idx_tup_fetch,0) AS idx_tup_fetch FROM pg_stat_user_tables WHERE schemaname='{schema}' AND relname='{table}'"
    );
    // A backend flushes its table counters at most every 10 s when idle: wait them out on both sides.
    tokio::time::sleep(Duration::from_secs(11)).await;
    let a = stores.psql(&sql)?;
    run_queries(api, queries, problems).await;
    tokio::time::sleep(Duration::from_secs(11)).await;
    let b = stores.psql(&sql)?;
    let g = |v: &Value, k: &str| v[0][k].as_u64().unwrap_or(0);
    let d = |k: &str| g(&b, k).saturating_sub(g(&a, k));
    let examined = d("seq_tup_read") + d("idx_tup_fetch");
    Ok((
        examined,
        format!(
            "pg_stat_user_tables: {} seq scans reading {} rows, {} index scans fetching {} rows",
            d("seq_scan"),
            d("seq_tup_read"),
            d("idx_scan"),
            d("idx_tup_fetch")
        ),
    ))
}

// ---------------------------------------------------------------- read-model indexes

#[derive(Default)]
struct ModelInfo {
    /// read model -> (paradigm, fields its query constraints filter on, equality only for search)
    lookups: BTreeMap<String, (String, Vec<String>)>,
}

impl ModelInfo {
    fn load(dir: &std::path::Path) -> Result<ModelInfo> {
        let mut paradigm: BTreeMap<String, String> = BTreeMap::new();
        let mut rules: Vec<(String, String)> = Vec::new();
        let mut files: Vec<_> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "yaml" || x == "yml"))
            .collect();
        files.sort();
        for f in files {
            let text = std::fs::read_to_string(&f)?;
            for doc in serde_yaml::Deserializer::from_str(&text) {
                let Ok(v) = serde_yaml::Value::deserialize(doc) else { continue };
                let kind = v.get("kind").and_then(|k| k.as_str()).unwrap_or("");
                let name = v.get("name").and_then(|k| k.as_str()).unwrap_or("").to_string();
                if kind == "read-model" {
                    paradigm.insert(name, v.get("paradigm").and_then(|p| p.as_str()).unwrap_or("tabular").to_string());
                } else if kind == "query" {
                    let rm = v.get("readModel").and_then(|r| r.as_str()).unwrap_or("").to_string();
                    for c in v.get("constraints").and_then(|c| c.as_sequence()).into_iter().flatten() {
                        if let Some(r) = c.get("rule").and_then(|r| r.as_str()) {
                            rules.push((rm.clone(), r.to_string()));
                        }
                    }
                }
            }
        }
        let mut lookups: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
        for (rm, rule) in rules {
            let p = paradigm.get(&rm).cloned().unwrap_or_else(|| "tabular".into());
            for field in row_fields(&rule) {
                let eq = rule.contains(&format!("row.{field} =")) || rule.contains(&format!("= row.{field}"));
                if p != "search-index" || eq {
                    let e = lookups.entry(rm.clone()).or_insert_with(|| (p.clone(), Vec::new()));
                    if !e.1.contains(&field) {
                        e.1.push(field);
                    }
                }
            }
        }
        Ok(ModelInfo { lookups })
    }
}

use serde::Deserialize as _;

fn row_fields(rule: &str) -> Vec<String> {
    rule.match_indices("row.")
        .map(|(i, _)| rule[i + 4..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>())
        .filter(|s| !s.is_empty())
        .collect()
}

fn indexes(stores: &Stores, m: &ModelInfo) -> Outcome {
    if m.lookups.is_empty() {
        return unfit("no query constraint filters on a read-model field");
    }
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let rels = match stores.relations() {
        Ok(r) => r,
        Err(e) => return verdict(vec![format!("store: {e:#}")], vec![]),
    };
    // Every index as (relation, leading key in lower case).
    let leading: Vec<(String, String)> = match &stores.read {
        Some((_, Kind::Mongo)) => match stores.mongo(
            "const out=[]; db.adminCommand({listDatabases:1}).databases.map(d=>d.name).filter(n=>!['admin','local','config'].includes(n)).forEach(n=>{const d=db.getSiblingDB(n); d.getCollectionNames().filter(c=>!c.startsWith('system.')).forEach(c=>d.getCollection(c).getIndexes().forEach(i=>out.push({rel:n+'.'+c, key:Object.keys(i.key)[0]})))}); print(JSON.stringify(out))",
        ) {
            Ok(v) => v.as_array().cloned().unwrap_or_default().iter().map(|r| (r["rel"].as_str().unwrap_or("").to_string(), r["key"].as_str().unwrap_or("").to_lowercase())).collect(),
            Err(e) => return verdict(vec![format!("store: {e:#}")], vec![]),
        },
        Some((_, Kind::Postgres { .. })) => match stores.psql("SELECT schemaname || '.' || tablename AS rel, indexdef FROM pg_indexes WHERE schemaname NOT IN ('pg_catalog','information_schema')") {
            Ok(v) => v
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|r| {
                    let def = r["indexdef"].as_str().unwrap_or("");
                    let cols = def.split_once(" USING ").map(|x| x.1).unwrap_or(def);
                    let inner = cols.split_once('(').map(|x| x.1).unwrap_or("");
                    let mut depth = 0;
                    let first: String = inner
                        .chars()
                        .take_while(|c| {
                            match c {
                                '(' => depth += 1,
                                ')' if depth == 0 => return false,
                                ')' => depth -= 1,
                                ',' if depth == 0 => return false,
                                _ => {}
                            }
                            true
                        })
                        .collect();
                    (r["rel"].as_str().unwrap_or("").to_string(), first.replace('"', "").to_lowercase())
                })
                .collect(),
            Err(e) => return verdict(vec![format!("store: {e:#}")], vec![]),
        },
        None => return skip("no Mongo or Postgres service"),
    };
    for (rm, (paradigm, fields)) in &m.lookups {
        let rel_names: Vec<String> = matching(&rels, rm).into_iter().map(|r| r.0).collect();
        if rel_names.is_empty() {
            problems.push(format!("read model {rm}: no collection or table found after the run"));
            continue;
        }
        let keys: Vec<&String> = leading.iter().filter(|(r, _)| rel_names.contains(r)).map(|(_, k)| k).collect();
        for f in fields {
            let (a, b) = (f.to_lowercase(), snake(f));
            let hit = keys
                .iter()
                .any(|k| *k == &a || *k == &b || k.ends_with(&format!(".{a}")) || k.contains(&format!("'{a}'")) || k.contains(&format!("'{b}'")));
            if !hit {
                problems.push(format!(
                    "read model {rm} ({paradigm}, {}): no index leads with {f}; leading keys: {}",
                    rel_names.join(", "),
                    keys.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")
                ));
            }
        }
        info.push(format!("{rm}: {} on {}", fields.join(", "), rel_names.join(", ")));
    }
    let mut o = verdict(problems, info);
    o.detail
        .push("rule: every field a query constraint compares on a tabular read model, and every field compared with = on a search-index one".into());
    o
}

// ---------------------------------------------------------------- the runtime contract (1002)

/// Sends every command at once, released together, without the client's retry of a lost race.
async fn burst(api: &Arc<Api>, cmds: Vec<(String, Value)>) -> Vec<Sent> {
    let gate = Arc::new(tokio::sync::Barrier::new(cmds.len()));
    let mut handles = Vec::new();
    for (path, body) in cmds {
        let (api, gate) = (api.clone(), gate.clone());
        handles.push(tokio::spawn(async move {
            gate.wait().await;
            let text = body.to_string();
            let t = Instant::now();
            match api.post(&path, &text, None).await {
                Ok(a) => Sent { id: a.body.get("id").and_then(Value::as_str).map(String::from), raw: brief(&a.raw, 300), status: a.status, answer: a.body, path, body, secs: t.elapsed().as_secs_f64() },
                Err(e) => Sent { status: 0, id: None, raw: format!("{e:#}"), path, body, ..Default::default() },
            }
        }));
    }
    let mut out = Vec::new();
    for h in handles {
        if let Ok(s) = h.await {
            out.push(s);
        }
    }
    out
}

async fn catalog(api: &Api) -> Result<Value> {
    let a = api.get("_dev/catalog").await?;
    if a.status != 200 {
        bail!("_dev/catalog answered {}", a.status);
    }
    Ok(a.body)
}

/// A value of the field's type that a create accepts.
fn plausible_named(name: &str, t: &str, salt: &str) -> Value {
    match t {
        "string" if name.to_lowercase().contains("email") => json!(format!("conform.{salt}@example.org")),
        "string" => json!(format!("Conform {name} {salt}")),
        "integer" => json!(7),
        "number" => json!(49),
        _ => plausible(t),
    }
}

/// The aggregate a subject belongs to, from the event window (C4's `aggregate`, lower case).
async fn aggregate_of(api: &Api, id: &str) -> Option<(String, usize)> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        if let Ok(a) = api.get("_dev/events").await {
            let rows: Vec<&Value> = a.body.as_array().into_iter().flatten().filter(|r| to_ev(r).agg_id == id).collect();
            if let Some(r) = rows.first() {
                return Some((r.get("aggregate").and_then(Value::as_str).unwrap_or("").to_lowercase(), rows.len()));
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    None
}

/// 1002 section 4: 8 creates of one caller-assigned id at once, exactly one wins.
async fn duplicate_create(api: &Arc<Api>) -> Outcome {
    let cat = match catalog(api).await {
        Ok(c) => c,
        Err(e) => return verdict(vec![format!("{e:#}")], vec![]),
    };
    let mut creates = Vec::new();
    for ctx in cat.get("contexts").and_then(Value::as_array).into_iter().flatten() {
        for c in ctx.get("commands").and_then(Value::as_array).into_iter().flatten() {
            let fields: Vec<(String, String)> = c
                .get("fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|f| (f["name"].as_str().unwrap_or("").to_string(), f["type"].as_str().unwrap_or("string").to_string()))
                .collect();
            if c.get("lifecycle").and_then(Value::as_str) == Some("create") && fields.iter().any(|(n, _)| n == "id") {
                creates.push((c.get("path").and_then(Value::as_str).unwrap_or("").trim_start_matches('/').to_string(), fields));
            }
        }
    }
    if creates.is_empty() {
        return unfit("no create takes a caller-assigned id in this app (external-systems has two)");
    }
    let stamp = chrono::Local::now().format("%H%M%S").to_string();
    let mut problems = Vec::new();
    let mut info = Vec::new();
    for (k, (path, fields)) in creates.iter().enumerate() {
        let id = format!("conform-dup-{stamp}-{k}");
        let mut body = serde_json::Map::new();
        for (n, t) in fields {
            body.insert(n.clone(), plausible_named(n, t, &format!("dup{k}")));
        }
        body.insert("id".into(), json!(id));
        let body = Value::Object(body);
        let mut sent = burst(api, (0..8).map(|_| (path.clone(), body.clone())).collect()).await;
        let won = sent.iter().filter(|s| s.ok()).count();
        if won != 1 {
            let eg = sent.iter().find(|s| !s.ok()).or(sent.first()).map(|s| format!("{} {}", s.status, s.raw)).unwrap_or_default();
            problems.push(format!("POST {path}: {won} of 8 same-id creates accepted, expected exactly 1; e.g. {eg}"));
            continue;
        }
        let Some((agg, events)) = aggregate_of(api, &id).await else {
            problems.push(format!("POST {path}: the accepted create of {id} left no event in _dev/events within 15 s"));
            continue;
        };
        if events != 1 {
            problems.push(format!("POST {path}: subject {id} holds {events} events after 8 same-id creates, expected 1"));
        }
        let want = json!({ "error": "CONFLICT", "message": format!("Subject /{agg}/{id} already has events"), "details": { "errorCode": "SUBJECT_NOT_PRISTINE" } });
        sent.push(fire(api, path, &body).await);
        let mut wrong = 0;
        for s in sent.iter().filter(|s| !s.ok()) {
            if s.status != 409 || s.answer != want {
                wrong += 1;
                if wrong <= 3 {
                    problems.push(format!("POST {path}: a create of the taken id {id} answered {} {}, expected 409 {want}", s.status, s.raw));
                }
            }
        }
        info.push(format!("POST {path}: 1 of 8 concurrent creates accepted, {} answers checked against {want}", sent.len() - 1));
    }
    verdict(problems, info)
}

/// How often a write that lost its race on a boundary was tried, from its message.
fn boundary_tries(cmd: &str, message: &str) -> Option<u32> {
    message.strip_prefix(cmd)?.strip_prefix(" lost ")?.split_once(" concurrent writes on ")?.0.parse().ok()
}

/// The answer a contended write may give under 1002 section 5: a 2xx, a domain refusal, or a
/// lost race with the contract's code and message.
fn race_answer(cmd: &str, s: &Sent) -> Result<&'static str, String> {
    if s.ok() {
        return Ok("accepted");
    }
    let code = s.answer.pointer("/details/errorCode").and_then(Value::as_str).unwrap_or("");
    let msg = s.answer.get("message").and_then(Value::as_str).unwrap_or("");
    let error = s.answer.get("error").and_then(Value::as_str).unwrap_or("");
    if s.status != 409 || error != "CONFLICT" {
        return Err(format!("{} {}", s.status, s.raw));
    }
    match code {
        "ILLEGAL_TRANSITION" | "GUARD_VIOLATION" | "INVARIANT_VIOLATION" => Ok("domain refusal"),
        "CONCURRENCY_CONFLICT" if msg == format!("{cmd} lost 3 concurrent writes") => Ok("lost race"),
        "CONCURRENT_WRITE" if boundary_tries(cmd, msg).is_some_and(|n| n == 16 || (n < 16 && s.secs >= WRITE_DEADLINE_S)) => Ok("lost race"),
        _ => Err(format!("409 {}", s.raw)),
    }
}

/// Classifies the answers of one contended burst; every subject must have one accepted write.
fn classify(what: &str, sent: &[Sent], subject: &str, problems: &mut Vec<String>, tally: &mut BTreeMap<&'static str, usize>) {
    let mut accepted: BTreeMap<String, usize> = BTreeMap::new();
    for s in sent {
        let cmd = s.path.rsplit('/').next().unwrap_or("");
        let key = s.body.get(subject).map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_default();
        accepted.entry(key.clone()).or_insert(0);
        match race_answer(cmd, s) {
            Ok(kind) => {
                *tally.entry(kind).or_insert(0) += 1;
                if kind == "accepted" {
                    *accepted.get_mut(&key).unwrap() += 1;
                }
            }
            Err(e) => {
                if problems.len() < 20 {
                    problems.push(format!("{what}: POST {} on {key} answered {e}", s.path));
                }
            }
        }
    }
    for (key, n) in accepted {
        if n == 0 {
            problems.push(format!("{what}: no write on {key} was accepted"));
        }
    }
}

/// 1002 section 5: contended mutates without the client retry; every answer must be one the contract allows.
async fn lost_race(api: &Arc<Api>, p: &Plan) -> Outcome {
    let mut problems = Vec::new();
    let mut tally: BTreeMap<&'static str, usize> = BTreeMap::new();
    if p.app == "library" {
        let reader = fire(api, "members/register-reader", &json!({ "name": "Racer Leserin", "email": "conform.lostrace@example.org" })).await;
        let copies = fire_all(api, (0..2).map(|k| ("circulation/add-copy".to_string(), conform_copy(9000 + k))).collect()).await;
        let (Some(reader), true) = (reader.id.clone(), copies.iter().all(|c| c.id.is_some())) else {
            return verdict(vec![format!("setup refused: reader {} {}, copies {:?}", reader.status, reader.raw, copies.iter().map(|c| c.status).collect::<Vec<_>>())], vec![]);
        };
        let copy_ids: Vec<String> = copies.iter().filter_map(|c| c.id.clone()).collect();
        let mut cmds = Vec::new();
        for copy in &copy_ids {
            for k in 0..16 {
                cmds.push(("circulation/check-out-copy".to_string(), json!({ "id": copy, "readerId": reader, "email": format!("conform.lr{k}@example.org"), "dueAt": "2099-03-01T17:00:00Z", "remindAt": "2099-02-26T08:00:00Z" })));
            }
        }
        classify("check-out race", &burst(api, cmds).await, "id", &mut problems, &mut tally);
        let mut loans = Vec::new();
        for copy in &copy_ids {
            match wait_rows(api, &format!("circulation/list-loans?copyId={copy}"), 1, Duration::from_secs(30)).await.first().and_then(|r| r.get("id")).and_then(Value::as_str) {
                Some(id) => loans.push(id.to_string()),
                None => problems.push(format!("the loan of copy {copy} never showed in list-loans")),
            }
        }
        let mut cmds = Vec::new();
        for loan in &loans {
            for k in 0..16 {
                cmds.push(("circulation/renew-loan".to_string(), json!({ "id": loan, "dueAt": format!("2099-05-{:02}T17:00:00Z", k + 1), "remindAt": "2099-05-01T08:00:00Z" })));
            }
        }
        classify("renew race (boundary)", &burst(api, cmds).await, "id", &mut problems, &mut tally);
        let cmds = (0..16).map(|k| ("members/register-reader".to_string(), json!({ "name": format!("Racer {k}"), "email": "conform.lostrace2@example.org" }))).collect();
        classify("same e-mail race (boundary)", &burst(api, cmds).await, "email", &mut problems, &mut tally);
    } else {
        let subjects = fire_all(api, (0..2).map(|k| (p.create_path.to_string(), (p.create_body)(980_000 + k))).collect()).await;
        let ids: Vec<String> = subjects.iter().filter_map(|s| s.id.clone()).collect();
        if ids.len() != 2 {
            return verdict(vec![format!("setup: creates answered {:?}", subjects.iter().map(|s| (s.status, s.raw.clone())).collect::<Vec<_>>())], vec![]);
        }
        for round in 0..2 {
            let mut cmds = Vec::new();
            for k in 0..32 {
                for id in &ids {
                    cmds.push((p.rename_path.to_string(), json!({ "id": id, p.rename_field: format!("Conform race {round}-{k}") })));
                }
            }
            classify(&format!("rename race {round}"), &burst(api, cmds).await, "id", &mut problems, &mut tally);
        }
    }
    let info = vec![format!(
        "answers: {}",
        tally.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", ")
    )];
    verdict(problems, info)
}

/// The 1002 subscription shape: `id`, `state`; `event {id, type}`, `error`, `attempts`, `since` once stuck.
fn subscription_shape(s: &Value) -> Result<(), String> {
    let str_at = |k: &str| s.get(k).and_then(Value::as_str).is_some();
    if !str_at("id") {
        return Err("no string id".into());
    }
    let state = s.get("state").and_then(Value::as_str).unwrap_or("");
    if !["running", "retrying", "halted"].contains(&state) {
        return Err(format!("state {:?} is not running, retrying or halted", s.get("state")));
    }
    if state != "running" {
        let ev = s.get("event");
        if ev.and_then(|e| e.get("id")).and_then(Value::as_str).is_none() || ev.and_then(|e| e.get("type")).and_then(Value::as_str).is_none() {
            return Err(format!("a {state} entry needs event {{id, type}} as strings"));
        }
        if !str_at("error") || !str_at("since") || s.get("attempts").and_then(Value::as_u64).is_none() {
            return Err(format!("a {state} entry needs error and since as strings and attempts as a number"));
        }
    }
    Ok(())
}

/// 1002 section 3: both health routes, every subscription running after a normal run.
async fn health(api: &Api) -> Outcome {
    let start = Instant::now();
    loop {
        let mut problems = Vec::new();
        let mut waiting = Vec::new();
        let mut info = Vec::new();
        match api.get("health").await {
            Ok(a) if a.status == 200 => {
                match a.body.pointer("/status/subscriptions").and_then(Value::as_str) {
                    Some("OK") => {}
                    Some(x) => problems.push(format!("/health status.subscriptions is {x}: {}", brief(&a.raw, 300))),
                    None => problems.push(format!("/health has no status.subscriptions: {}", brief(&a.raw, 300))),
                }
                match a.body.get("haltedSubscriptions").and_then(Value::as_array) {
                    Some(h) if h.is_empty() => {}
                    Some(h) => {
                        for e in h {
                            if let Err(x) = subscription_shape(e) {
                                problems.push(format!("/health haltedSubscriptions entry has the wrong shape ({x}): {e}"));
                            }
                        }
                        problems.push(format!("/health haltedSubscriptions: {}", Value::Array(h.clone())));
                    }
                    None => problems.push("/health has no haltedSubscriptions array".into()),
                }
            }
            Ok(a) => problems.push(format!("/health answered {}: {}", a.status, brief(&a.raw, 200))),
            Err(e) => problems.push(format!("/health: {e}")),
        }
        match api.get("health/subscriptions").await {
            Ok(a) if a.status == 200 => match a.body.get("subscriptions").and_then(Value::as_array) {
                Some(subs) if !subs.is_empty() => {
                    let mut states: BTreeMap<String, usize> = BTreeMap::new();
                    for s in subs {
                        let id = s.get("id").and_then(Value::as_str);
                        let state = s.get("state").and_then(Value::as_str).unwrap_or("");
                        *states.entry(state.to_string()).or_insert(0) += 1;
                        if let Err(x) = subscription_shape(s) {
                            problems.push(format!("/health/subscriptions entry has the wrong shape ({x}): {s}"));
                            continue;
                        }
                        match (id, state) {
                            (None, _) => problems.push(format!("/health/subscriptions entry without an id: {s}")),
                            (_, "running") => {}
                            (_, "retrying") => waiting.push(format!("subscription {s} is retrying")),
                            _ => problems.push(format!("subscription {s}")),
                        }
                    }
                    info.push(format!("{} subscriptions: {}", subs.len(), states.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", ")));
                }
                _ => problems.push(format!("/health/subscriptions lists no subscriptions: {}", brief(&a.raw, 200))),
            },
            Ok(a) => problems.push(format!("/health/subscriptions answered {}: {}", a.status, brief(&a.raw, 200))),
            Err(e) => problems.push(format!("/health/subscriptions: {e}")),
        }
        let transient = problems.is_empty() && !waiting.is_empty();
        if !transient || start.elapsed() >= Duration::from_secs(30) {
            problems.extend(waiting.into_iter().map(|w| format!("after 30 s: {w}")));
            return verdict(problems, info);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// What a restart must leave alone: the event window, the outbound calls and every list query.
#[derive(PartialEq, Clone, Debug)]
struct Snapshot {
    events: Vec<String>,
    calls: BTreeMap<String, (u64, u64)>,
    reads: BTreeMap<String, String>,
}

async fn snapshot(api: &Api, lists: &[String], mock: Option<&mock::Shared>) -> Snapshot {
    let events = match api.get("_dev/events").await {
        Ok(a) => a
            .body
            .as_array()
            .map(|r| r.iter().map(to_ev).map(|e| format!("{} {} {}", e.key, e.label, e.agg_id)).collect())
            .unwrap_or_else(|| vec![format!("status {}", a.status)]),
        Err(e) => vec![format!("error {e}")],
    };
    let calls = mock.map(|m| m.lock().unwrap().counts.clone()).unwrap_or_default();
    let mut reads = BTreeMap::new();
    for q in lists {
        let v = match api.get(&format!("{q}?pageSize=50")).await {
            Ok(a) if a.status == 200 => {
                let mut rows: Vec<String> = items(&a.body).iter().map(|r| r.to_string()).collect();
                rows.sort();
                format!("total {:?}: {}", a.body.get("total").and_then(Value::as_u64), rows.join("\n"))
            }
            Ok(a) => format!("status {}", a.status),
            Err(e) => format!("error {e}"),
        };
        reads.insert(q.clone(), v);
    }
    Snapshot { events, calls, reads }
}

fn differences(a: &Snapshot, b: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    if a.events != b.events {
        let new: Vec<&String> = b.events.iter().filter(|k| !a.events.contains(k)).take(5).collect();
        out.push(format!("the event window changed: {} events before, {} after, new: {new:?}", a.events.len(), b.events.len()));
    }
    if a.calls != b.calls {
        out.push(format!("outbound calls changed: {:?} before, {:?} after", a.calls, b.calls));
    }
    for (q, v) in &a.reads {
        if b.reads.get(q) != Some(v) {
            out.push(format!("{q} changed: {} before, {} after", v.chars().take(160).collect::<String>(), b.reads.get(q).map(|x| x.chars().take(160).collect::<String>()).unwrap_or_default()));
        }
    }
    out
}

/// 1002 section 7: restart the app's own containers; nothing may be dispatched or projected again.
async fn restart(api: &Api, st: &Stack, base: &str, mock: Option<&mock::Shared>) -> Outcome {
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let cat = match catalog(api).await {
        Ok(c) => c,
        Err(e) => return verdict(vec![format!("{e:#}")], vec![]),
    };
    let lists: Vec<String> = cat
        .get("contexts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|c| c.get("queries").and_then(Value::as_array).cloned().unwrap_or_default())
        .filter(|q| q.get("kind").and_then(Value::as_str) == Some("list"))
        .filter_map(|q| q.get("path").and_then(Value::as_str).map(|p| p.trim_start_matches('/').to_string()))
        .collect();
    // Quiet first: two identical snapshots 2 s apart, so nothing in flight is mistaken for a replay.
    let start = Instant::now();
    let mut before = snapshot(api, &lists, mock).await;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let next = snapshot(api, &lists, mock).await;
        if next == before {
            break;
        }
        before = next;
        if start.elapsed() >= Duration::from_secs(120) {
            return verdict(vec!["the app never went quiet within 120 s before the restart".into()], vec![]);
        }
    }
    let services: Vec<String> = std::fs::read(st.compose_dir.join("compose.bench.yaml"))
        .ok()
        .and_then(|b| serde_yaml::from_slice::<serde_yaml::Value>(&b).ok())
        .map(|d| stack::app_services(&d))
        .unwrap_or_default();
    if services.is_empty() {
        return verdict(vec!["no built service in compose.bench.yaml to restart".into()], vec![]);
    }
    let mut args = vec!["restart"];
    args.extend(services.iter().map(String::as_str));
    if let Err(e) = stack::compose(st, &args, false) {
        return verdict(vec![format!("{e:#}")], vec![]);
    }
    if let Err(e) = stack::wait_ready(&api.client, base, Duration::from_secs(300)).await {
        return verdict(vec![format!("after the restart: {e}")], vec![]);
    }
    if let Err(e) = stack::wait_worker_alive(st, Duration::from_secs(300)).await {
        return verdict(vec![format!("after the restart: {e}")], vec![]);
    }
    info.push(format!("restarted {} and ready again after {:.1} s", services.join(", "), start.elapsed().as_secs_f64()));
    // Watch long enough for a subscription without a cursor to start over from the first event.
    let watch = Instant::now();
    let mut last = Vec::new();
    while watch.elapsed() < Duration::from_secs(15) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = snapshot(api, &lists, mock).await;
        last = differences(&before, &now);
        if let Some(d) = last.iter().find(|d| d.starts_with("the event window") || d.starts_with("outbound")) {
            problems.push(format!("after the restart {d}"));
            last.clear();
            break;
        }
    }
    for d in last.into_iter().take(5) {
        problems.push(format!("15 s after the restart a read model still differs: {d}"));
    }
    if let Ok(a) = api.get("health/subscriptions").await {
        if a.status == 200 {
            info.push(format!("subscriptions after the restart: {}", brief(&a.raw, 300)));
        }
    }
    info.push(format!("{} events in the window, {} list queries compared, outbound calls {:?}", before.events.len(), lists.len(), before.calls));
    verdict(problems, info)
}

// ---------------------------------------------------------------- check 4: odd inputs

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn plausible(t: &str) -> Value {
    match t {
        "integer" => json!(1),
        "number" => json!(1.5),
        "boolean" => json!(true),
        "array" => json!(["x"]),
        _ => json!("x"),
    }
}

fn wrong(t: &str) -> Vec<Value> {
    match t {
        "integer" => vec![json!("zwölf"), json!(1.5), json!(1e300)],
        "number" => vec![json!("abc"), json!(true)],
        "boolean" => vec![json!("ja"), json!(1)],
        "array" => vec![json!("x"), json!({"a": 1})],
        _ => vec![json!(12345), json!({"$gt": ""}), json!(["x"])],
    }
}

async fn odd_inputs(api: &Arc<Api>, plan: Option<&Plan>, stores: &Stores) -> Outcome {
    let cat = match api.get("_dev/catalog").await {
        Ok(a) if a.status == 200 => a.body,
        Ok(a) => return verdict(vec![format!("_dev/catalog answered {}", a.status)], vec![]),
        Err(e) => return verdict(vec![format!("_dev/catalog: {e}")], vec![]),
    };
    let mut posts: Vec<(String, String, String)> = Vec::new();
    let mut gets: Vec<(String, String)> = Vec::new();
    for ctx in cat.get("contexts").and_then(Value::as_array).into_iter().flatten() {
        for c in ctx.get("commands").and_then(Value::as_array).into_iter().flatten() {
            let path = c.get("path").and_then(Value::as_str).unwrap_or("").trim_start_matches('/').to_string();
            let lifecycle = c.get("lifecycle").and_then(Value::as_str).unwrap_or("");
            let fields: Vec<(String, String)> = c
                .get("fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|f| (f["name"].as_str().unwrap_or("").to_string(), f["type"].as_str().unwrap_or("string").to_string()))
                .collect();
            let base: serde_json::Map<String, Value> = fields.iter().map(|(n, t)| (n.clone(), plausible(t))).collect();
            let mut add = |what: &str, body: String| posts.push((path.clone(), what.to_string(), body));
            add("empty body", String::new());
            add("broken JSON", "{".into());
            add("JSON array", "[]".into());
            add("JSON null", "null".into());
            add("empty object", "{}".into());
            let has_id = fields.iter().any(|(n, _)| n == "id");
            if has_id && lifecycle != "create" {
                for (what, id) in [
                    ("unknown id", json!(UNKNOWN_ID)),
                    ("malformed id", json!(MALFORMED_ID)),
                    ("empty id", json!("")),
                    ("id with slashes", json!("a/b/../c")),
                    ("very long id", json!("x".repeat(600))),
                    ("numeric id", json!(42)),
                ] {
                    let mut b = base.clone();
                    b.insert("id".into(), id);
                    add(what, Value::Object(b).to_string());
                }
            }
            for (n, t) in &fields {
                for w in wrong(t).into_iter().chain([Value::Null]) {
                    let mut b = base.clone();
                    if has_id && lifecycle != "create" && n != "id" {
                        b.insert("id".into(), json!(UNKNOWN_ID));
                    }
                    b.insert(n.clone(), w.clone());
                    add(&format!("{n} = {w}"), Value::Object(b).to_string());
                }
            }
        }
        for q in ctx.get("queries").and_then(Value::as_array).into_iter().flatten() {
            let path = q.get("path").and_then(Value::as_str).unwrap_or("").trim_start_matches('/').to_string();
            gets.push((path.clone(), "no parameters".into()));
            gets.push((format!("{path}?zz=1"), "unknown parameter".into()));
            gets.push((format!("{path}?page=0&pageSize=0"), "page 0".into()));
            for p in q.get("params").and_then(Value::as_array).into_iter().flatten() {
                let n = p["name"].as_str().unwrap_or("");
                let vals: &[&str] = match p["type"].as_str().unwrap_or("string") {
                    "integer" | "number" => &["abc", "-1", "99999999999999999999", "1e309"],
                    "boolean" => &["ja"],
                    _ => &[MALFORMED_ID, "'; --", "%", "\u{0}", "a,b", ""],
                };
                for v in vals {
                    gets.push((format!("{path}?{n}={}", pct(v)), format!("{n} = {v:?}")));
                }
                gets.push((format!("{path}?{n}=a&{n}=b"), format!("{n} twice")));
            }
        }
    }
    let mut problems = Vec::new();
    let sem = Arc::new(Semaphore::new(8));
    let mut hs = Vec::new();
    for (path, what, body) in posts.clone() {
        let (api, sem) = (api.clone(), sem.clone());
        hs.push(tokio::spawn(async move {
            let _p = sem.acquire().await.unwrap();
            let r = api.post(&path, &body, None).await;
            (
                format!("POST {path} ({what})"),
                r.map(|a| (a.status, brief(&a.raw, 200))).map_err(|e| e.to_string()),
            )
        }));
    }
    for (path, what) in gets.clone() {
        let (api, sem) = (api.clone(), sem.clone());
        hs.push(tokio::spawn(async move {
            let _p = sem.acquire().await.unwrap();
            let r = api.get(&path).await;
            (
                format!("GET {path} ({what})"),
                r.map(|a| (a.status, brief(&a.raw, 200))).map_err(|e| e.to_string()),
            )
        }));
    }
    let mut by_class: BTreeMap<String, u64> = BTreeMap::new();
    for h in hs {
        let Ok((what, r)) = h.await else { continue };
        match r {
            Ok((s, raw)) => {
                *by_class.entry(format!("{}xx", s / 100)).or_insert(0) += 1;
                if s >= 500 {
                    problems.push(format!("{what} answered {s}: {raw}"));
                }
            }
            Err(e) => {
                *by_class.entry("no answer".into()).or_insert(0) += 1;
                problems.push(format!("{what}: no answer: {e}"));
            }
        }
    }
    let mut info = vec![format!(
        "{} POSTs and {} GETs: {}",
        posts.len(),
        gets.len(),
        by_class.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", ")
    )];
    match api.get("_dev/catalog").await {
        Ok(a) if a.status == 200 => {}
        other => problems.push(format!("the app is not healthy after the odd inputs: _dev/catalog {:?}", other.map(|a| a.status).ok())),
    }
    // An odd create that was accepted must not stop the projections: a fresh create still shows.
    if let Some(p) = plan {
        let body = (p.create_body)(990_001);
        let s = fire(api, p.create_path, &body).await;
        if !s.ok() {
            problems.push(format!("a valid {} after the odd inputs answered {}: {}", p.create_path, s.status, s.raw));
        } else {
            let start = Instant::now();
            let token = (p.create_token)(&body);
            let id = s.id.clone().unwrap_or_default();
            let mut seen = false;
            while start.elapsed() < Duration::from_secs(60) && !seen {
                seen = match &p.read {
                    Read::One(q) if p.app != "library" => api
                        .get(&q.replace("{id}", &id).replace("{token}", &token))
                        .await
                        .ok()
                        .is_some_and(|a| a.status == 200 && !items(&a.body).is_empty()),
                    _ => {
                        let q = match p.app {
                            "library" => "members/list-readers?status=registered".to_string(),
                            _ => "listing/find-companies?q=conform".to_string(),
                        };
                        api.scan(&q, 50)
                            .await
                            .ok()
                            .is_some_and(|(rows, _)| rows.iter().any(|r| r.get("id").and_then(Value::as_str) == Some(id.as_str())))
                    }
                };
                if !seen {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            if seen {
                info.push(format!("a valid create after the odd inputs reached the read side in {:.1} s", start.elapsed().as_secs_f64()));
            } else {
                problems.insert(0, format!("a valid {} after the odd inputs never reached the read side within 60 s: a projection stopped", p.create_path));
                for line in stores.error_lines(8) {
                    info.push(format!("log: {line}"));
                }
            }
        }
    }
    verdict(problems, info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(app: &str, checks: &[(&str, &str, bool)]) -> Report {
        let checks = checks.iter().map(|(n, s, outside)| Outcome { name: n.to_string(), status: s.to_string(), outside: *outside, ..Default::default() }).collect();
        Report { app: app.into(), checks, ..Default::default() }
    }

    fn code(reports: &[Report], asked: &[&str]) -> i32 {
        Tally::of(reports, &asked.iter().map(|a| a.to_string()).collect::<Vec<_>>()).exit_code()
    }

    #[test]
    fn only_a_run_whose_selected_checks_all_ran_and_passed_exits_0() {
        let pass = || report("todo", &[("a", "PASS", false)]);
        assert_eq!(code(&[pass()], &["catalog"]), 0);
        assert_eq!(code(&[pass(), report("library", &[("a", "FAIL", false)])], &["catalog"]), 1);
        assert_eq!(code(&[pass(), report("library", &[("b", "SKIP", false)])], &["catalog"]), 3);
        assert_eq!(code(&[pass(), report("library", &[("a", "SKIP", false)])], &["a"]), 0);
        assert_eq!(code(&[pass(), report("library", &[("b", "SKIP", true)])], &["catalog"]), 0);
        assert_eq!(code(&[pass(), report("library", &[("b", "SKIP", true)])], &["a", "b"]), 3);
        assert_eq!(code(&[pass()], &["a", "b"]), 3);
        assert_eq!(code(&[report("todo", &[("concurrent-writers", "PASS", false)])], &["concurrency"]), 0);
        // The default set names nothing: a check no app of the run fits is skipped, a named one has to run.
        let todo = || report("todo", &[("subscription-health", "PASS", false), ("duplicate-create", "SKIP", true), ("search-narrowing", "SKIP", true)]);
        assert_eq!(code(&[todo()], &[]), 0);
        assert_eq!(code(&[todo()], &["duplicate-create"]), 3);
        assert_eq!(code(&[todo()], &["health", "narrowing"]), 3);
        assert_eq!(code(&[todo(), report("external-systems", &[("duplicate-create", "PASS", false)])], &["duplicate-create"]), 0);
        assert_eq!(code(&[report("todo", &[])], &["catalog"]), 3);
        assert_eq!(code(&[], &["catalog"]), 3);
        let broken = Report { error: Some("boot".into()), ..Default::default() };
        assert_eq!(code(&[pass(), broken], &["catalog"]), 2);
    }

    #[test]
    fn an_id_the_catalog_does_not_have_stops_no_other_check() {
        let retired = Outcome { name: "old".into(), ..skip(NOT_IN_THE_CATALOG) };
        let mut r = report("todo", &[("a", "PASS", false)]);
        r.checks.push(retired);
        let t = Tally::of(&[r], &["catalog".into()]);
        assert_eq!((t.passed.len(), t.unrun.clone(), t.exit_code()), (1, vec!["old".to_string()], 3));
    }

    #[test]
    fn a_check_on_several_apps_counts_once() {
        let t = Tally::of(&[report("todo", &[("a", "PASS", false), ("b", "SKIP", true)]), report("feel", &[("a", "FAIL", false)])], &["catalog".into()]);
        assert_eq!((t.passed.len(), t.failed.len(), t.skipped.len(), t.runs), (0, 1, 1, [1, 1, 1]));
    }

    fn row(id: u64, agg: &str, ev: &str) -> Value {
        json!({ "id": id.to_string(), "aggregate": "t", "aggregate_id": agg, "playhead": null, "event": ev, "payload": { "id": agg } })
    }

    #[test]
    fn the_feed_stitches_windows_and_flags_an_event_behind_one_already_read() {
        let mut f = Feed::default();
        f.merge(&[row(2, "a", "x.task_added"), row(1, "b", "task-added")]);
        assert_eq!(f.log.len(), 2);
        f.merge(&[row(4, "c", "task-added"), row(3, "d", "task-added"), row(2, "a", "task-added")]);
        assert_eq!(f.log.len(), 4);
        assert!(f.late.is_empty());
        // id 5 committed before 6 was read? No: 5 shows up after 6 was already seen.
        f.merge(&[row(6, "e", "task-added"), row(4, "c", "task-added")]);
        f.merge(&[row(6, "e", "task-added"), row(5, "f", "task-added"), row(4, "c", "task-added")]);
        assert_eq!(f.late.len(), 1);
        assert_eq!(f.count("task-added", |e| e.agg_id == "a"), 1);
        assert_eq!(label("io.esdm.Task_Added"), "task-added");
    }

    #[test]
    fn read_model_names_match_their_containers() {
        let names = vec![
            ("app.catalog".to_string(), 10),
            ("app.catalog_words".to_string(), 99),
            ("app.titles".to_string(), 3),
            ("public.circulation_catalogrow".to_string(), 10),
        ];
        assert_eq!(matching(&names, "catalog").iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["app.catalog"]);
        assert_eq!(matching(&names[3..], "catalog").len(), 1);
        assert_eq!(matching(&names, "companies-tuned").len(), 0);
        assert_eq!(snake("readerId"), "reader_id");
        assert_eq!(row_fields("list contains(row.branchCodes, branch) and row.status = s"), vec!["branchCodes", "status"]);
        assert_eq!(pct("a b$"), "a%20b%24");
    }

    fn answer(status: u16, body: Value) -> Sent {
        Sent { path: "tasks/rename-task".into(), body: json!({}), status, id: None, raw: body.to_string(), answer: body, ..Default::default() }
    }

    #[test]
    fn a_subscription_entry_has_the_contract_shape() {
        assert!(subscription_shape(&json!({ "id": "a", "state": "running", "event": null, "error": null, "attempts": 0, "since": "t" })).is_ok());
        assert!(subscription_shape(&json!({ "id": "a", "state": "halted", "event": { "id": "1", "type": "x" }, "error": "e", "attempts": 3, "since": "t" })).is_ok());
        assert!(subscription_shape(&json!({ "id": "a", "state": "halted", "eventId": "1", "type": "x", "error": "e" })).is_err());
        assert!(subscription_shape(&json!({ "id": "a", "state": "stopped" })).is_err());
        assert!(subscription_shape(&json!({ "state": "running" })).is_err());
    }

    #[test]
    fn a_lost_race_may_answer_only_what_the_runtime_contract_allows() {
        let lost = json!({ "error": "CONFLICT", "message": "rename-task lost 3 concurrent writes", "details": { "errorCode": "CONCURRENCY_CONFLICT", "command": "rename-task" } });
        assert_eq!(race_answer("rename-task", &answer(409, lost)), Ok("lost race"));
        let refusal = json!({ "error": "CONFLICT", "message": "x", "details": { "errorCode": "ILLEGAL_TRANSITION" } });
        assert_eq!(race_answer("rename-task", &answer(409, refusal)), Ok("domain refusal"));
        let boundary = json!({ "error": "CONFLICT", "message": "renew-loan lost 16 concurrent writes on at-most-two-renewals", "details": { "errorCode": "CONCURRENT_WRITE" } });
        assert_eq!(race_answer("renew-loan", &answer(409, boundary)), Ok("lost race"));
        let early = json!({ "error": "CONFLICT", "message": "renew-loan lost 3 concurrent writes on at-most-two-renewals", "details": { "errorCode": "CONCURRENT_WRITE" } });
        assert!(race_answer("renew-loan", &answer(409, early.clone())).is_err());
        assert_eq!(race_answer("renew-loan", &Sent { secs: 20.1, ..answer(409, early) }), Ok("lost race"));
        let wrong_message = json!({ "error": "CONFLICT", "message": "conflict", "details": { "errorCode": "CONCURRENCY_CONFLICT" } });
        assert!(race_answer("rename-task", &answer(409, wrong_message)).is_err());
        assert!(race_answer("rename-task", &answer(500, json!({}))).is_err());
        assert_eq!(race_answer("rename-task", &answer(200, json!({ "id": "a" }))), Ok("accepted"));
    }
}
