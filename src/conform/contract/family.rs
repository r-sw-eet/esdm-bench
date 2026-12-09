//! The family decisions of wave 3 as black-box checks: the api/worker split (D1), feed reads through a
//! store outage (D3), configuration errors (D4), durable halts and the repair CLI (D5), foreign events
//! (D7) and the /health shape (D10, 1001 sections 2 and 4). HTTP, Docker and the stores only.

use super::*;
use std::collections::BTreeSet;

pub mod catalog;
mod fault_proxy;
mod round6;

pub(super) use round6::{feed_transport_cut, pm_concurrent_steps, pm_send_halts_instance_only, pm_timer_without_position};

const ROLES: [&str; 2] = ["api", "worker"];

// ---------------------------------------------------------------- shapes

/// A `haltedSubscriptions` entry (D10): `{id, event {id, type}, error, attempts, since}`.
fn halted_subscription_entry(e: &Value) -> Result<(), String> {
    let s = |k: &str| e.get(k).and_then(Value::as_str).is_some();
    if !s("id") {
        return Err("no string id".into());
    }
    if e.get("state").and_then(Value::as_str) != Some("halted") {
        return Err(format!("state {:?} is not \"halted\"", e.get("state")));
    }
    let ev = e.get("event");
    if ev.and_then(|x| x.get("id")).and_then(Value::as_str).is_none() || ev.and_then(|x| x.get("type")).and_then(Value::as_str).is_none() {
        return Err("no event {id, type} as strings".into());
    }
    if !s("error") || e.get("attempts").and_then(Value::as_u64).is_none() {
        return Err("error must be a string, attempts a number".into());
    }
    iso_since(e)
}

/// `since` an ISO 8601 date-time (1002 section 3).
fn iso_since(e: &Value) -> Result<(), String> {
    match e.get("since").and_then(Value::as_str) {
        Some(t) if chrono::DateTime::parse_from_rfc3339(t).is_ok() => Ok(()),
        other => Err(format!("since {other:?} is not an ISO 8601 date-time")),
    }
}

/// One entry of `subscriptions` (1002 section 3): `running` needs id and state, `retrying` and `halted` all six keys.
fn subscription_shape(e: &Value) -> Result<(), String> {
    match e.get("state").and_then(Value::as_str) {
        _ if e.get("id").and_then(Value::as_str).is_none() => Err("no string id".into()),
        Some("running") => Ok(()),
        Some("retrying") | Some("halted") => {
            let mut h = e.clone();
            if let Some(m) = h.as_object_mut() {
                m.insert("state".into(), json!("halted"));
            }
            halted_subscription_entry(&h)
        }
        other => Err(format!("state {other:?} is not running, retrying or halted")),
    }
}

/// `{id, type}` with both strings.
fn id_type(v: Option<&Value>) -> bool {
    let full = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    v.is_some_and(|x| full(x, "id") && full(x, "type"))
}

/// A `haltedProcesses` entry (1002 section 3): `{id: "pm_<manager>_1", instance, command: {id, type} | null,
/// error, attempts, since}`, and `event: {id, type}` when `command` is null.
fn halted_process_entry(e: &Value) -> Result<(), String> {
    let s = |k: &str| e.get(k).and_then(Value::as_str);
    match s("id") {
        Some(id) if id.starts_with("pm_") && id.ends_with("_1") => {}
        other => return Err(format!("id {other:?} is not pm_<manager>_1")),
    }
    for k in ["instance", "error", "since"] {
        if s(k).is_none() {
            return Err(format!("{k} is not a string"));
        }
    }
    match e.get("command") {
        Some(Value::Null) if !id_type(e.get("event")) => return Err("command null without event {id, type}".into()),
        Some(Value::Null) => {}
        c if !id_type(c) => return Err("command is neither {id, type} nor null".into()),
        _ => {}
    }
    if e.get("attempts").and_then(Value::as_u64).is_none() {
        return Err("attempts is not a number".into());
    }
    iso_since(e)
}

fn degraded_entry(e: &Value) -> Result<(), String> {
    for k in ["id", "since", "error"] {
        if e.get(k).and_then(Value::as_str).is_none() {
            return Err(format!("{k} is not a string"));
        }
    }
    Ok(())
}

/// What is wrong with a /health body (or `ops status` output) against D10.
fn d10_problems(body: &Value) -> Vec<String> {
    let mut p = Vec::new();
    for k in ["subscriptions", "processes", "worker"] {
        if body.pointer(&format!("/status/{k}")).and_then(Value::as_str).is_none() {
            p.push(format!("no status.{k} string"));
        }
    }
    for k in ["haltedSubscriptions", "haltedProcesses", "degraded"] {
        match body.get(k).and_then(Value::as_array) {
            None => p.push(format!("no {k} array")),
            Some(list) => {
                for e in list {
                    let r = match k {
                        "haltedSubscriptions" => halted_subscription_entry(e),
                        "haltedProcesses" => halted_process_entry(e),
                        _ => degraded_entry(e),
                    };
                    if let Err(x) = r {
                        p.push(format!("{k} entry {e}: {x}"));
                    }
                }
            }
        }
    }
    p
}

/// The sorted key paths of a JSON value (`a.b`, `list[].c`): two outputs have the same shape when these agree.
fn key_shape(v: &Value) -> String {
    fn walk(v: &Value, at: &str, out: &mut BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    let p = if at.is_empty() { k.clone() } else { format!("{at}.{k}") };
                    out.insert(p.clone());
                    walk(x, &p, out);
                }
            }
            Value::Array(l) => {
                for x in l {
                    walk(x, &format!("{at}[]"), out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    walk(v, "", &mut out);
    out.into_iter().collect::<Vec<_>>().join(" ")
}

fn ids_in(body: &Value, key: &str, field: &str) -> Vec<String> {
    body.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(|e| e.get(field).and_then(Value::as_str).map(String::from)).collect()
}

/// The subscription ids 1001 section 4 gives the model's read models, policies, process managers and handlers.
fn expected_subscriptions(model: &std::path::Path) -> Result<BTreeSet<String>> {
    use serde::Deserialize as _;
    let mut out = BTreeSet::new();
    for entry in std::fs::read_dir(model).with_context(|| format!("read {}", model.display()))? {
        let f = entry?.path();
        if !f.extension().is_some_and(|x| x == "yaml" || x == "yml") {
            continue;
        }
        let text = std::fs::read_to_string(&f)?;
        for doc in serde_yaml::Deserializer::from_str(&text) {
            let Ok(v) = serde_yaml::Value::deserialize(doc) else { continue };
            let name = v.get("name").and_then(|n| n.as_str()).unwrap_or("").replace('-', "_").to_lowercase();
            match v.get("kind").and_then(|k| k.as_str()).unwrap_or("") {
                "read-model" => out.insert(format!("{name}_1")),
                "policy" => out.insert(format!("policy_{name}_1")),
                "process-manager" => out.insert(format!("pm_{name}_1")),
                "event-handler" => out.insert(format!("handler_{name}_1")),
                _ => false,
            };
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- the repair CLI and the roles

struct Ops {
    code: i32,
    json: Option<Value>,
    text: String,
    missing: bool,
}

fn ops(cx: &Ctx<'_>, args: &[&str]) -> Ops {
    if !stack::has_service(cx.st, "worker") {
        return Ops { code: -1, json: None, text: "the stack has no worker service to run it in (D1)".into(), missing: true };
    }
    match stack::ops(cx.st, args) {
        Ok(a) => {
            let json = serde_json::from_str::<Value>(a.stdout.trim()).ok().or_else(|| a.stdout.lines().rev().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(Value::is_object)));
            Ops { code: a.code, json, text: brief(format!("{}{}", a.stdout, a.stderr).trim(), 400), missing: a.missing() }
        }
        Err(e) => Ops { code: -1, json: None, text: format!("{e:#}"), missing: false },
    }
}

/// What is wrong with the JSON of a successful repair command against 1001 M16.
fn repair_shape(sub: &str, j: &Value) -> Vec<String> {
    let mut p = Vec::new();
    let s = |k: &str| j.get(k).and_then(Value::as_str).is_some();
    let n = |k: &str| j.get(k).and_then(Value::as_u64).is_some();
    let obj_or_null = |k: &str| j.get(k).is_some_and(|v| v.is_null() || id_type(Some(v)));
    let ok = match sub {
        "retry" => s("retried") && id_type(j.get("event")),
        "skip" => s("skipped") && id_type(j.get("event")),
        "retry-instance" => s("retried") && s("instance") && n("inbox"),
        "skip-instance" => s("skipped") && s("instance") && n("inbox") && obj_or_null("command") && obj_or_null("event"),
        _ => true,
    };
    if !ok {
        p.push(match sub {
            "retry" => "expected {\"retried\": <subscription>, \"event\": {id, type}}",
            "skip" => "expected {\"skipped\": <subscription>, \"event\": {id, type}}",
            "retry-instance" => "expected {\"retried\": <pm>, \"instance\", \"inbox\": <number>}",
            _ => "expected {\"skipped\": <pm>, \"instance\", \"command\": {id, type} | null, \"event\": {id, type} | null, \"inbox\": <number>}",
        }.to_string());
    }
    p
}

/// Runs one repair command: exit 0 and the 1001 M16 JSON, else a problem. The JSON's key shape goes to `info`.
fn repair(cx: &Ctx<'_>, args: &[&str], problems: &mut Vec<String>, info: &mut Vec<String>) -> bool {
    let o = ops(cx, args);
    let line = format!("ops {}", args.join(" "));
    if o.missing {
        problems.push(format!("D5: the worker image has no `ops` repair CLI ({line}: {})", o.text));
        return false;
    }
    if o.code != 0 {
        problems.push(format!("D5: `{line}` exited {}: {}", o.code, o.text));
    }
    match &o.json {
        Some(j) if j.is_object() => {
            if o.code == 0 {
                for x in repair_shape(args[0], j) {
                    problems.push(format!("1001 M16: `{line}` printed {j}: {x}"));
                }
            }
            info.push(format!("`{line}` JSON keys: {}", key_shape(j)));
        }
        _ => problems.push(format!("D5: `{line}` printed no JSON object: {}", o.text)),
    }
    o.code == 0
}

/// A repair command that must be refused: its exit code and `{error, message}` with the error code (1001 M16).
fn refused(cx: &Ctx<'_>, args: &[&str], code: i32, error: Option<&str>, problems: &mut Vec<String>) {
    let o = ops(cx, args);
    if o.missing {
        return;
    }
    let line = format!("ops {}", args.join(" "));
    if o.code != code {
        problems.push(format!("1001 M16: `{line}` exited {}, expected {code}: {}", o.code, o.text));
    }
    if let Some(want) = error {
        let got = o.json.as_ref().and_then(|j| j.get("error")).and_then(Value::as_str);
        if got != Some(want) || o.json.as_ref().and_then(|j| j.get("message")).and_then(Value::as_str).is_none() {
            problems.push(format!("1001 M16: `{line}` printed {}, expected {{\"error\": \"{want}\", \"message\"}}", o.text));
        }
    }
}

/// `ops status` with `want` halts or not: exit 1 or 0, the D10 shape, and the halted ids it names.
fn ops_status(cx: &Ctx<'_>, halted: bool, names: &[(&str, &str)], problems: &mut Vec<String>, info: &mut Vec<String>) {
    let o = ops(cx, &["status"]);
    if o.missing {
        problems.push(format!("D5: the worker image has no `ops` repair CLI (`ops status`: {})", o.text));
        return;
    }
    let want = if halted { 1 } else { 0 };
    if o.code != want {
        problems.push(format!("D5: `ops status` exited {} {}, expected {want}: {}", o.code, if halted { "with a halt" } else { "with nothing halted" }, o.text));
    }
    let Some(j) = o.json else {
        problems.push(format!("D5: `ops status` printed no JSON: {}", o.text));
        return;
    };
    for x in d10_problems(&j) {
        problems.push(format!("1001 M16: `ops status` does not print the /health shape: {x}"));
    }
    if j.get("subscriptions").and_then(Value::as_array).is_none_or(|l| l.iter().any(|e| subscription_shape(e).is_err())) {
        problems.push("1001 M16: `ops status` has no `subscriptions` array in the 1002 section 3 shape".into());
    }
    for (key, id) in names {
        let field = if *key == "haltedProcesses" { "instance" } else { "id" };
        if !ids_in(&j, key, field).iter().any(|x| x == id) {
            problems.push(format!("D5: `ops status` {key} does not name {id}: {}", brief(&j.to_string(), 300)));
        }
    }
    info.push(format!("`ops status` JSON keys: {}", key_shape(&j)));
}

/// (service, container) of every app service: the roles.
fn roles(st: &Stack) -> Result<Vec<(String, String)>> {
    Ok(services(st)?.into_iter().filter(|s| s.app).filter_map(|s| container(st, &s.name).ok().map(|c| (s.name, c))).collect())
}

fn stop(ids: &[String]) {
    let mut args = vec!["stop", "-t", "30"];
    args.extend(ids.iter().map(String::as_str));
    let _ = docker(&args);
}

/// Records the exits of a stack's containers as they happen: Docker keeps only its last 256 events, which on a
/// busy machine is less than a minute.
struct Deaths {
    child: std::process::Child,
    seen: std::sync::Arc<std::sync::Mutex<Vec<(String, i64)>>>,
}

impl Deaths {
    fn watch(st: &Stack) -> Result<Deaths> {
        let label = format!("label=com.docker.compose.project={}", st.project);
        let mut child = Command::new("docker")
            .args(["events", "--since", &now_stamp(), "--filter", &label, "--filter", "event=die", "--format", "{{.Actor.ID}} {{.Actor.Attributes.exitCode}}"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let out = child.stdout.take().ok_or_else(|| anyhow!("docker events has no output"))?;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        std::thread::spawn(move || {
            for line in std::io::BufRead::lines(std::io::BufReader::new(out)).map_while(Result::ok) {
                if let Some((id, code)) = line.split_once(' ').and_then(|(id, c)| Some((id.to_string(), c.trim().parse().ok()?))) {
                    sink.lock().unwrap().push((id, code));
                }
            }
        });
        Ok(Deaths { child, seen })
    }

    /// Exit codes of one container since `watch`. An ended recording is an error, never "no exits".
    fn of(&mut self, c: &str) -> Result<Vec<i64>> {
        if let Some(s) = self.child.try_wait()? {
            bail!("`docker events` ended early ({s}), the exit codes are not known");
        }
        let id = inspect(c, "{{.Id}}");
        Ok(self.seen.lock().unwrap().iter().filter(|(i, _)| *i == id).map(|(_, code)| *code).collect())
    }
}

impl Drop for Deaths {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn wait_service_up(st: &Stack, svc: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Ok(c) = container(st, svc) {
            let s = inspect(&c, "{{.State.Running}} {{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}");
            if s == "true healthy" || s == "true none" {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// Recreates a store service, with `swap` replaced in its command and healthcheck (another token), or as written.
async fn recreate(st: &Stack, svc: &str, swap: Option<(&str, &str)>) -> Result<()> {
    let mut args: Vec<String> = ["compose", "-p", &st.project, "-f", "compose.bench.yaml"].iter().map(|s| s.to_string()).collect();
    if let Some((from, to)) = swap {
        let doc: serde_yaml::Value = serde_yaml::from_slice(&std::fs::read(st.compose_dir.join("compose.bench.yaml"))?)?;
        let service = doc.get("services").and_then(|s| s.get(svc)).ok_or_else(|| anyhow!("no service {svc}"))?;
        let mut over = serde_yaml::Mapping::new();
        for key in ["command", "healthcheck"] {
            if let Some(v) = service.get(key) {
                over.insert(key.into(), serde_yaml::from_str(&serde_yaml::to_string(v)?.replace(from, to))?);
            }
        }
        let mut svcs = serde_yaml::Mapping::new();
        svcs.insert(svc.into(), serde_yaml::Value::Mapping(over));
        let mut root = serde_yaml::Mapping::new();
        root.insert("services".into(), serde_yaml::Value::Mapping(svcs));
        std::fs::write(st.compose_dir.join("compose.ct.yaml"), serde_yaml::to_string(&root)?)?;
        args.extend(["-f".to_string(), "compose.ct.yaml".to_string()]);
    }
    args.extend(["up", "-d", "--no-deps", "--force-recreate", svc].iter().map(|s| s.to_string()));
    let out = Command::new("docker").args(&args).current_dir(&st.compose_dir).output()?;
    if !out.status.success() {
        bail!("recreate {svc}: {}", String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>());
    }
    if !wait_service_up(st, svc, Duration::from_secs(120)).await {
        bail!("{svc} not up after recreating it");
    }
    Ok(())
}

/// An environment value with the store host `host` replaced by `to` (URL host, user@host, bare host or host:port).
fn swap_host(value: &str, host: &str, to: &str) -> String {
    if value == host {
        return to.to_string();
    }
    let mut v = value.to_string();
    for (a, b) in [("//", ":"), ("//", "/"), ("@", ":"), ("@", "/"), ("//", ""), ("@", "")] {
        let from = format!("{a}{host}{b}");
        if b.is_empty() {
            if v.ends_with(&from) {
                v = format!("{}{a}{to}", &v[..v.len() - from.len()]);
            }
        } else {
            v = v.replace(&from, &format!("{a}{to}{b}"));
        }
    }
    if v.starts_with(&format!("{host}:")) {
        v = format!("{to}{}", &v[host.len()..]);
    }
    v
}

/// Recreates the app's services, created but not started, with every reference to `host` in their environment
/// pointed at `to`; `None` recreates them as the compose file has them. Returns the variables it changed.
fn recreate_roles(st: &Stack, svcs: &[Svc], host: Option<(&str, &str)>) -> Result<Vec<String>> {
    let mut args: Vec<String> = ["compose", "-p", &st.project, "-f", "compose.bench.yaml"].iter().map(|s| s.to_string()).collect();
    let mut changed = Vec::new();
    let apps: Vec<&Svc> = svcs.iter().filter(|s| s.app).collect();
    if let Some((h, to)) = host {
        let mut over = serde_yaml::Mapping::new();
        for s in &apps {
            let mut env = serde_yaml::Mapping::new();
            for (k, v) in &s.env {
                let w = swap_host(v, h, to);
                if &w != v {
                    changed.push(format!("{}.{k}", s.name));
                    env.insert(k.clone().into(), w.into());
                }
            }
            let mut svc = serde_yaml::Mapping::new();
            svc.insert("environment".into(), serde_yaml::Value::Mapping(env));
            over.insert(s.name.clone().into(), serde_yaml::Value::Mapping(svc));
        }
        let mut root = serde_yaml::Mapping::new();
        root.insert("services".into(), serde_yaml::Value::Mapping(over));
        std::fs::write(st.compose_dir.join("compose.ct.yaml"), serde_yaml::to_string(&root)?)?;
        args.extend(["-f".to_string(), "compose.ct.yaml".to_string()]);
    }
    args.extend(["up", "--no-start", "--no-deps", "--force-recreate"].iter().map(|s| s.to_string()));
    args.extend(apps.iter().map(|s| s.name.clone()));
    let out = Command::new("docker").args(&args).current_dir(&st.compose_dir).output()?;
    if !out.status.success() {
        bail!("recreate the app's services: {}", String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>());
    }
    Ok(changed)
}

async fn wait_halt(cx: &Ctx<'_>, timeout: Duration, pred: impl Fn(&Value) -> bool) -> Option<Value> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(e) = halted_subscriptions(cx).await.unwrap_or_default().into_iter().find(&pred) {
            return Some(e);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    None
}

async fn subscriptions(cx: &Ctx<'_>) -> Vec<Value> {
    get_json(cx, "health/subscriptions", Duration::from_secs(5)).await.and_then(|(_, b, _)| b.get("subscriptions").and_then(Value::as_array).cloned()).unwrap_or_default()
}

fn sid(e: &Value) -> String {
    e.get("id").and_then(Value::as_str).unwrap_or("?").to_string()
}

fn state(e: &Value) -> String {
    format!(
        "{} (event {}, error {})",
        e.get("state").and_then(Value::as_str).unwrap_or("?"),
        e.get("event").cloned().unwrap_or(Value::Null),
        brief(e.get("error").and_then(Value::as_str).unwrap_or(""), 120)
    )
}

async fn title_shown(cx: &Ctx<'_>, title: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if all_rows(cx, "cataloging/list-titles").await.iter().any(|r| r.get("title").and_then(Value::as_str) == Some(title)) {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// ---------------------------------------------------------------- D10: the /health shape

pub(super) async fn health_shape(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let expected = match cx.model.as_deref() {
        Some(m) => expected_subscriptions(m)?,
        None => BTreeSet::new(),
    };
    // The worker registers its subscriptions in the store; give it a moment on a fresh stack.
    let start = Instant::now();
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let mut entries = Vec::new();
    while start.elapsed() < Duration::from_secs(60) {
        entries = subscriptions(cx).await;
        ids = entries.iter().map(sid).collect();
        if !ids.is_empty() && expected.is_subset(&ids) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    match get_json(cx, "health", Duration::from_secs(5)).await {
        Some((200, body, raw)) => {
            for x in d10_problems(&body) {
                problems.push(format!("D10: /health {x}: {}", brief(&raw, 300)));
            }
            for k in ["subscriptions", "processes", "worker"] {
                let v = body.pointer(&format!("/status/{k}")).and_then(Value::as_str);
                if v.is_some() && v != Some("OK") {
                    problems.push(format!("D10: on a fresh stack /health status.{k} is {v:?}, expected OK"));
                }
            }
            for k in ["haltedSubscriptions", "haltedProcesses", "degraded"] {
                if body.get(k).and_then(Value::as_array).is_some_and(|l| !l.is_empty()) {
                    problems.push(format!("D10: on a fresh stack /health {k} is not empty: {}", body[k]));
                }
            }
            for k in ["httpApi", "eventStore", "readStore", "worker"] {
                if body.pointer(&format!("/status/{k}")).and_then(Value::as_str).is_none() {
                    problems.push(format!("1001 section 2 (M16): /health has no status.{k}"));
                }
            }
            info.push(format!("/health keys: {}", key_shape(&body)));
        }
        Some((status, _, raw)) => problems.push(format!("D10: /health answered {status}: {}", brief(&raw, 200))),
        None => problems.push("D10: /health did not answer".into()),
    }
    for e in &entries {
        if let Err(x) = subscription_shape(e) {
            problems.push(format!("1002 section 3: /health/subscriptions entry in the wrong shape ({x}): {e}"));
        } else if e.get("state").and_then(Value::as_str) != Some("running") {
            problems.push(format!("on a fresh stack subscription {} is {}", sid(e), state(e)));
        }
    }
    if entries.is_empty() {
        problems.push("1002 section 3: /health/subscriptions lists no subscription".into());
    }
    if !expected.is_empty() {
        let missing: Vec<&String> = expected.difference(&ids).collect();
        let extra: Vec<&String> = ids.difference(&expected).collect();
        if !missing.is_empty() {
            problems.push(format!("1001 section 4: /health/subscriptions lacks {missing:?} (the model's read models, policies, process managers and handlers); it lists {ids:?}"));
        }
        if !extra.is_empty() {
            problems.push(format!("1001 section 4: /health/subscriptions lists ids the model does not name {extra:?} (expected {expected:?})"));
        }
    }
    if expected.is_empty() {
        problems.push("harness: the model names no subscription (no model directory for this app), so /health/subscriptions is not compared with it".into());
    }
    info.push(format!("subscriptions: {ids:?}"));
    let library = cx.model.as_deref().and_then(|m| m.parent()).and_then(|p| p.file_name()).is_some_and(|n| n == "library");
    if library {
        real_halts_shape(cx, &mut problems, &mut info).await?;
    }
    Ok(verdict(problems, info))
}

/// Every field of a real halted subscription and a real halted process instance, in /health,
/// /health/subscriptions and `ops status` (1002 section 3, 1001 M16).
async fn real_halts_shape(cx: &Ctx<'_>, problems: &mut Vec<String>, info: &mut Vec<String>) -> Result<()> {
    let stores = Stores::detect(cx.st)?;
    let tag = tag();
    let token = format!("ct-shape-{tag}");
    let rows = RowPoison::install(&stores, cx.st, "titles", &token, false)?;
    let mut b = title_body(&tag, 1);
    b["title"] = json!(token);
    post(cx, "cataloging/catalog-title", b).await;
    let sub = wait_halt(cx, Duration::from_secs(90), |_| true).await;
    if sub.is_none() {
        problems.push("harness: no subscription halted within 90 s of a title its projection cannot store, the halted entry shape is unchecked".into());
    }
    // A process manager instance halted on its command.
    let t = tap(cx);
    let readers = active_readers(cx, &tag, 1, problems).await;
    let copy_ids = copies(cx, &tag, 1, problems).await;
    let mut inst = None;
    let mut events = None;
    if let (Some(_), Some(copy)) = (readers.first(), copy_ids.first()) {
        match EventPoison::install(cx, &stores, "fine-charged", &format!("ct-shape-pm-{tag}")).await {
            Ok(p) => {
                inst = halt_instance(cx, &t, copy, &format!("ct-shape-pm-{tag}"), &tag, problems).await.map(|x| x.1);
                events = Some(p);
            }
            Err(e) => info.push(format!("no store-side way to refuse a process manager's command here ({e:#}): the haltedProcesses shape is unchecked")),
        }
    }
    t.close().await;
    let check = |what: &str, body: &Value, problems: &mut Vec<String>| {
        for x in d10_problems(body) {
            problems.push(format!("1002 section 3: {what} with real halts {x}"));
        }
        let subs = body.get("haltedSubscriptions").and_then(Value::as_array).cloned().unwrap_or_default();
        if sub.is_some() && subs.is_empty() {
            problems.push(format!("1002 section 3: {what} lists no halted subscription while one is halted"));
        }
        if sub.is_some() && body.pointer("/status/subscriptions").and_then(Value::as_str) != Some("HALTED") {
            problems.push(format!("1002 section 3: {what} status.subscriptions is not HALTED with a halted subscription"));
        }
        let procs = body.get("haltedProcesses").and_then(Value::as_array).cloned().unwrap_or_default();
        if inst.is_some() && procs.is_empty() {
            problems.push(format!("1002 section 3: {what} lists no halted process instance while one is halted"));
        }
        if inst.is_some() && body.pointer("/status/processes").and_then(Value::as_str) != Some("HALTED") {
            problems.push(format!("1002 section 3: {what} status.processes is not HALTED with a halted instance"));
        }
    };
    match get_json(cx, "health", Duration::from_secs(5)).await {
        Some((200, body, raw)) => {
            check("/health", &body, problems);
            info.push(format!("/health with real halts: {}", brief(&raw, 600)));
        }
        other => problems.push(format!("1002 section 3: /health with real halts answered {:?}", other.map(|x| x.0))),
    }
    if let Some(e) = &sub {
        let listed = subscriptions(cx).await.into_iter().find(|x| sid(x) == sid(e));
        match listed {
            Some(x) => {
                if let Err(m) = subscription_shape(&x).and_then(|_| halted_subscription_entry(&x)) {
                    problems.push(format!("1002 section 3: /health/subscriptions entry of the halted {} in the wrong shape ({m}): {x}", sid(e)));
                }
            }
            None => problems.push(format!("1002 section 3: /health/subscriptions does not list the halted {}", sid(e))),
        }
    }
    let o = ops(cx, &["status"]);
    match o.json.as_ref() {
        Some(j) => check("`ops status`", j, problems),
        None if o.missing => {}
        None => problems.push(format!("1001 M16: `ops status` with real halts printed no JSON: {}", o.text)),
    }
    rows.remove(&stores)?;
    if let Some(p) = events {
        p.remove(&stores)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- D1: one image, two roles

pub(super) async fn role_split(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let svcs = services(cx.st)?;
    let names: Vec<String> = svcs.iter().filter(|s| s.app).map(|s| s.name.clone()).collect();
    info.push(format!("process shape: {}", stack::process_shape(cx.st)));
    for r in ROLES {
        if !names.iter().any(|n| n == r) {
            problems.push(format!("D1: no `{r}` service among the app's services {names:?}"));
        }
    }
    if !problems.is_empty() {
        return Ok(verdict(problems, info));
    }
    let (api_c, worker_c) = (container(cx.st, "api")?, container(cx.st, "worker")?);
    let (ia, iw) = (inspect(&api_c, "{{.Image}}"), inspect(&worker_c, "{{.Image}}"));
    if ia != iw {
        problems.push(format!("D1: api and worker run different images ({ia} and {iw}): one image, two roles"));
    }
    for (c, want) in [(&api_c, "api"), (&worker_c, "worker")] {
        let env = inspect(c, "{{range .Config.Env}}{{println .}}{{end}}");
        let role = env.lines().find_map(|l| l.strip_prefix("APP_ROLE="));
        if role != Some(want) {
            problems.push(format!("D1: the {want} service runs with APP_ROLE {role:?}, expected {want:?}"));
        }
    }
    let orig: serde_yaml::Value = serde_yaml::from_slice(&std::fs::read(cx.st.compose_dir.join("compose.yaml"))?)?;
    if let Some(p) = orig.get("services").and_then(|s| s.get("worker")).and_then(|w| w.get("ports")).and_then(|p| p.as_sequence()).filter(|p| !p.is_empty()) {
        problems.push(format!("D1: the generated worker service publishes ports {p:?}: it serves no HTTP"));
    }
    let hc = inspect(&worker_c, "{{json .Config.Healthcheck}}");
    let test: String = serde_json::from_str::<Value>(&hc).ok().and_then(|v| v.get("Test").and_then(Value::as_array).map(|t| t.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))).unwrap_or_default();
    if !(test.contains("ops") && test.contains("status") && test.contains("--alive")) {
        problems.push(format!("D1: the worker's healthcheck is {test:?}, expected `ops status --alive`"));
    }
    for x in probe(cx, &tag, 0, true).await {
        problems.push(format!("with both roles up: {x}"));
    }
    let before: BTreeSet<String> = subscriptions(cx).await.iter().map(sid).collect();
    // The worker dies: the api still answers, and reads every status from the store.
    docker(&["kill", &worker_c])?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for _ in 0..5 {
        let cat = cx.api.get("_dev/catalog").await.map(|a| a.status).unwrap_or(0);
        if cat != 200 {
            seen.insert(format!("D1: with the worker killed /_dev/catalog answered {cat}"));
        }
        match get_json(cx, "health", Duration::from_secs(5)).await {
            Some((200, body, _)) => {
                for x in d10_problems(&body) {
                    seen.insert(format!("D1: with the worker killed /health {x}"));
                }
            }
            other => {
                seen.insert(format!("D1: with the worker killed /health answered {:?}", other.map(|x| (x.0, brief(&x.2, 160)))));
            }
        }
        let now: BTreeSet<String> = subscriptions(cx).await.iter().map(sid).collect();
        if now != before {
            seen.insert(format!("D1: with the worker killed /health/subscriptions lists {now:?}, before {before:?}: the api must read every status from the store"));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    problems.extend(seen);
    let name = format!("Rolle {tag}");
    let r = post(cx, "members/register-reader", json!({ "name": name, "email": format!("ct.role.{tag}@example.org") })).await;
    if !r.ok() {
        problems.push(format!("D1: with the worker killed the api refused a command ({}: {})", r.status, r.raw));
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    let reader_shown = |rows: Vec<Value>| rows.iter().any(|x| x.get("name").and_then(Value::as_str) == Some(name.as_str()));
    if reader_shown(all_rows(cx, "members/list-readers").await) {
        problems.push("D1: with the worker killed the new reader was projected anyway: the api runs subscriptions too".into());
    }
    docker(&["start", &worker_c])?;
    if let Err(e) = stack::wait_worker_alive(cx.st, Duration::from_secs(120)).await {
        problems.push(format!("the worker did not come back: {e}"));
    }
    let start = Instant::now();
    let mut shown = false;
    while start.elapsed() < Duration::from_secs(90) && !shown {
        shown = reader_shown(all_rows(cx, "members/list-readers").await);
        if !shown {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    if !shown {
        problems.push("D1: 90 s after the worker came back the reader written while it was down is still not in list-readers".into());
    }
    // The api dies: the worker keeps running.
    let started = inspect(&worker_c, "{{.State.StartedAt}}");
    docker(&["kill", &api_c])?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let w = inspect(&worker_c, "{{.State.Running}} {{.State.StartedAt}}");
    if w != format!("true {started}") {
        problems.push(format!("D1: killing the api stopped or restarted the worker ({w}, started {started} before)"));
    }
    docker(&["start", &api_c])?;
    ready(cx, Duration::from_secs(180)).await?;
    for x in probe(cx, &tag, 1, true).await {
        problems.push(format!("after each role was killed in turn: {x}"));
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- D3: feed reads through an outage

fn event_store(st: &Stack) -> Result<Svc> {
    let svcs = services(st)?;
    svcs.iter()
        .find(|s| s.image.contains("eventsourcingdb"))
        .or_else(|| svcs.iter().find(|s| s.image.starts_with("postgres")))
        .cloned()
        .ok_or_else(|| anyhow!("no EventSourcingDB and no PostgreSQL service"))
}

pub(super) async fn feed_outage(cx: &Ctx<'_>) -> Result<Outcome> {
    const OUTAGE: Duration = Duration::from_secs(40);
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    for x in probe(cx, &tag, 0, true).await {
        problems.push(format!("before the outage: {x}"));
    }
    if !problems.is_empty() {
        return Ok(verdict(problems, info));
    }
    let es = event_store(cx.st)?;
    let c = container(cx.st, &es.name)?;
    let started: Vec<(String, String, String)> = roles(cx.st)?.into_iter().map(|(n, id)| {
        let s = inspect(&id, "{{.State.StartedAt}}");
        (n, id, s)
    }).collect();
    let all: BTreeSet<String> = subscriptions(cx).await.iter().map(sid).collect();
    docker(&["stop", "-t", "30", &c])?;
    let start = Instant::now();
    let mut read_after: BTreeSet<String> = BTreeSet::new();
    let mut halted: BTreeMap<String, String> = BTreeMap::new();
    let mut health: BTreeSet<String> = BTreeSet::new();
    let mut last: Vec<Value> = Vec::new();
    while start.elapsed() < OUTAGE {
        match get_json(cx, "health", Duration::from_secs(5)).await {
            Some((200, body, _)) => {
                let s = body.pointer("/status/subscriptions").and_then(Value::as_str).unwrap_or("");
                if s == "HALTED" || s == "DEGRADED" {
                    health.insert(format!("D3: /health status.subscriptions read {s} within {} s of the outage (DEGRADED comes after 5 minutes of retrying, a transient failure never halts)", OUTAGE.as_secs()));
                }
                if body.get("degraded").and_then(Value::as_array).is_some_and(|d| !d.is_empty()) {
                    health.insert(format!("D3: /health degraded lists {} within {} s of the outage", body["degraded"], OUTAGE.as_secs()));
                }
            }
            other => {
                health.insert(format!("D1/D3: /health answered {:?} while the event store was down (it reads every status from the read store)", other.map(|x| (x.0, brief(&x.2, 160)))));
            }
        }
        last = subscriptions(cx).await;
        for e in &last {
            match e.get("state").and_then(Value::as_str) {
                Some("retrying") if e.pointer("/event/type").and_then(Value::as_str) == Some("read-after") && e.pointer("/event/id").and_then(Value::as_str).is_some() => {
                    read_after.insert(sid(e));
                }
                Some("halted") => {
                    halted.entry(sid(e)).or_insert_with(|| state(e));
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    for e in &last {
        if !read_after.contains(&sid(e)) {
            problems.push(format!("D3: during a {} s outage of the event store {} never showed `retrying` with event {{id: <cursor>, type: \"read-after\"}}; last {}", OUTAGE.as_secs(), sid(e), state(e)));
        }
    }
    for (id, s) in &halted {
        problems.push(format!("D3: the outage halted {id} ({s}): a store that went away is transient and never counts"));
    }
    problems.extend(health);
    docker(&["start", &c])?;
    if !wait_service_up(cx.st, &es.name, Duration::from_secs(120)).await {
        problems.push(format!("harness: {} did not come back", es.name));
        return Ok(verdict(problems, info));
    }
    let back = Instant::now();
    let mut running = false;
    while back.elapsed() < Duration::from_secs(90) && !running {
        let now = subscriptions(cx).await;
        running = !now.is_empty() && now.iter().all(|e| e.get("state").and_then(Value::as_str) == Some("running"));
        if !running {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    if !running {
        let now = subscriptions(cx).await;
        problems.push(format!("D3: 90 s after the event store came back not every subscription runs: {}", now.iter().filter(|e| e.get("state").and_then(Value::as_str) != Some("running")).map(|e| format!("{} {}", sid(e), state(e))).collect::<Vec<_>>().join("; ")));
    }
    for x in probe(cx, &tag, 1, true).await {
        problems.push(format!("D3: after the event store came back: {x}"));
    }
    for (n, id, s) in &started {
        let now = inspect(id, "{{.State.StartedAt}}");
        if &now != s {
            problems.push(format!("D3: the {n} role exited during the outage (started again at {now}): the feed retries a read error, it never ends"));
        }
    }
    info.push(format!("{} of {} subscriptions showed retrying read-after during the outage; running again after {:.1} s", read_after.len(), all.len(), back.elapsed().as_secs_f64()));
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- D4: configuration errors

/// Starts the roles on a broken configuration: each must exit non-zero within 60 s, and the api never be ready.
async fn boot_refused(cx: &Ctx<'_>, case: &str, problems: &mut Vec<String>, info: &mut Vec<String>) -> Result<()> {
    let rs = roles(cx.st)?;
    let ids: Vec<String> = rs.iter().map(|r| r.1.clone()).collect();
    let since = now_stamp();
    let mut deaths = Deaths::watch(cx.st)?;
    start_containers(&ids)?;
    let client = reqwest::Client::builder().pool_max_idle_per_host(0).timeout(Duration::from_secs(2)).build()?;
    let start = Instant::now();
    let mut ready_at = None;
    while start.elapsed() < Duration::from_secs(60) {
        let mut all = true;
        for (_, c) in &rs {
            all &= !deaths.of(c)?.is_empty();
        }
        if all {
            break;
        }
        for route in [stack::READY, stack::OLD_READY] {
            if ready_at.is_none() && client.get(format!("{}{route}", cx.base)).send().await.is_ok_and(|r| r.status().as_u16() == 200) {
                ready_at = Some((route, start.elapsed().as_secs_f64()));
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    for (n, c) in &rs {
        let codes = deaths.of(c)?;
        if codes.is_empty() {
            let log: Vec<String> = logs_since(c, &since).lines().rev().take(2).map(|l| brief(l, 200)).collect();
            problems.push(format!("D4: {case}: the {n} role ran for 60 s without exiting (a configuration error is never transient: probe every store at boot, exit 78, 1002 section 11). Last log: {log:?}"));
        } else if codes.iter().any(|c| *c != 78) {
            problems.push(format!("D4: {case}: the {n} role exited {codes:?}, expected 78 (1002 section 11) on every boot"));
        } else {
            info.push(format!("{case}: {n} exited {codes:?}"));
        }
    }
    if let Some((route, t)) = ready_at {
        problems.push(format!("D4: {case}: the api answered 200 on {route} {t:.1} s after it started"));
    }
    stop(&ids);
    Ok(())
}

async fn restart_roles(cx: &Ctx<'_>, case: &str, problems: &mut Vec<String>) -> bool {
    let ids: Vec<String> = roles(cx.st).unwrap_or_default().into_iter().map(|r| r.1).collect();
    if start_containers(&ids).is_err() {
        problems.push(format!("harness: after {case} the roles did not start"));
        return false;
    }
    if let Err(e) = ready(cx, Duration::from_secs(180)).await {
        problems.push(format!("harness: after {case} and its repair the app did not come back: {e} ({})", states(cx.st)));
        return false;
    }
    true
}

fn psql_in(stores: &Stores, pg: &Pg, db: &str, sql: &str) -> Result<String> {
    stores.exec(&pg.svc, &["psql", "-U", &pg.user, "-d", db, "-v", "ON_ERROR_STOP=1", "-At", "-c", sql])
}

pub(super) async fn config_errors(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let svcs = services(cx.st)?;
    let esdb = svcs.iter().find(|s| s.image.contains("eventsourcingdb")).cloned();
    let pgsvc = svcs.iter().find(|s| s.image.starts_with("postgres")).cloned();
    let pg = pg_of(cx.st)?;
    let mongo = svcs.iter().find(|s| s.image.starts_with("mongo")).cloned();
    let es = event_store(cx.st)?;
    let ids = || -> Vec<String> { roles(cx.st).unwrap_or_default().into_iter().map(|r| r.1).collect() };

    // An unresolvable host: a stopped container has no name in the compose network.
    let mut hosts: Vec<String> = mongo.iter().map(|m| m.name.clone()).collect();
    hosts.push(es.name.clone());
    for h in hosts {
        let case = format!("store {h} unresolvable at boot");
        stop(&ids());
        let c = container(cx.st, &h)?;
        stop(std::slice::from_ref(&c));
        boot_refused(cx, &case, &mut problems, &mut info).await?;
        docker(&["start", &c])?;
        if !wait_service_up(cx.st, &h, Duration::from_secs(120)).await || !restart_roles(cx, &case, &mut problems).await {
            return Ok(verdict(problems, info));
        }
    }
    // A host that never existed: inside a compose network the lookup fails with EAI_AGAIN, not ENOTFOUND.
    let mut hosts: Vec<String> = mongo.iter().map(|m| m.name.clone()).collect();
    hosts.push(es.name.clone());
    for h in hosts {
        let case = format!("store host {h} replaced by w3-no-such-store at boot");
        stop(&ids());
        let changed = recreate_roles(cx.st, &svcs, Some((&h, "w3-no-such-store")))?;
        if changed.is_empty() {
            info.push(format!("{case}: no environment variable of the app names {h}, the case does not apply"));
        } else {
            info.push(format!("{case}: {}", changed.join(", ")));
            boot_refused(cx, &case, &mut problems, &mut info).await?;
        }
        recreate_roles(cx.st, &svcs, None)?;
        if !restart_roles(cx, &case, &mut problems).await {
            return Ok(verdict(problems, info));
        }
    }
    // A wrong credential: the store gets another one, the app keeps its own.
    // EventSourcingDB takes no token shorter than 32 characters.
    let wrong = format!("ct-wrong-credential-{tag}-{}", "x".repeat(16));
    let pg_password = pgsvc.as_ref().and_then(|s| s.env.get("POSTGRES_PASSWORD").cloned()).filter(|_| pgsvc.as_ref().and_then(|s| s.env.get("POSTGRES_HOST_AUTH_METHOD")).map(String::as_str) != Some("trust"));
    let esdb_token = esdb.as_ref().and_then(|s| esdb_token(&s.command));
    let set_wrong = |on: bool| -> Result<()> {
        if let (Some(pg), Some(pw)) = (&pg, &pg_password) {
            psql(&stores, pg, &format!("ALTER USER \"{}\" WITH PASSWORD '{}'", pg.user, if on { wrong.as_str() } else { pw.as_str() }))?;
        }
        Ok(())
    };
    let case = "event store credential wrong at boot";
    stop(&ids());
    if let (Some(e), Some(t)) = (&esdb, &esdb_token) {
        recreate(cx.st, &e.name, Some((t.as_str(), wrong.as_str()))).await?;
        boot_refused(cx, case, &mut problems, &mut info).await?;
        recreate(cx.st, &e.name, None).await?;
    } else if pg_password.is_some() {
        set_wrong(true)?;
        boot_refused(cx, case, &mut problems, &mut info).await?;
        set_wrong(false)?;
    } else {
        info.push("the event store takes no password (no POSTGRES_PASSWORD or trust auth): the wrong-credential case does not apply".into());
    }
    if !restart_roles(cx, case, &mut problems).await {
        return Ok(verdict(problems, info));
    }
    // A missing database (3D000).
    if let Some(pg) = &pg {
        let case = "database missing at boot";
        stop(&ids());
        psql_in(&stores, pg, "template1", &format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' AND pid <> pg_backend_pid()", pg.db))?;
        psql_in(&stores, pg, "template1", &format!("ALTER DATABASE \"{}\" RENAME TO \"{}_ct\"", pg.db, pg.db))?;
        boot_refused(cx, case, &mut problems, &mut info).await?;
        psql_in(&stores, pg, "template1", &format!("ALTER DATABASE \"{}_ct\" RENAME TO \"{}\"", pg.db, pg.db))?;
        if !restart_roles(cx, case, &mut problems).await {
            return Ok(verdict(problems, info));
        }
    }
    // After boot the credential breaks: the feeds read with a configuration error, which counts (3, halt).
    for x in probe(cx, &tag, 0, false).await {
        problems.push(format!("before the runtime case: {x}"));
    }
    let runtime = if let (Some(e), Some(t)) = (&esdb, &esdb_token) {
        recreate(cx.st, &e.name, Some((t.as_str(), wrong.as_str()))).await?;
        true
    } else if let (Some(pg), true) = (&pg, pg_password.is_some()) {
        set_wrong(true)?;
        psql(&stores, pg, &format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = '{}' AND pid <> pg_backend_pid()", pg.user))?;
        true
    } else {
        false
    };
    if runtime {
        let start = Instant::now();
        let mut now = Vec::new();
        while start.elapsed() < Duration::from_secs(120) {
            now = subscriptions(cx).await;
            if !now.is_empty() && now.iter().all(|e| e.get("state").and_then(Value::as_str) == Some("halted")) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if now.is_empty() {
            problems.push("D3/D4: /health/subscriptions answered nothing while the event store refused the app's credential".into());
        }
        for e in &now {
            if e.get("state").and_then(Value::as_str) != Some("halted") {
                problems.push(format!("D3/D4: 120 s after the event store began to refuse the app's credential, {} is {}: a configuration error is never transient, 3 attempts and it halts", sid(e), state(e)));
            } else if e.get("attempts").and_then(Value::as_u64) != Some(3) {
                problems.push(format!("D3/D4: {} halted on the refused credential with attempts {:?}, expected 3", sid(e), e.get("attempts")));
            }
        }
        info.push(format!("runtime credential error: {}", now.iter().map(|e| format!("{} {}", sid(e), e.get("state").and_then(Value::as_str).unwrap_or("?"))).collect::<Vec<_>>().join(", ")));
        if let (Some(e), Some(_)) = (&esdb, &esdb_token) {
            recreate(cx.st, &e.name, None).await?;
        } else {
            set_wrong(false)?;
        }
    }
    // Missing tables at boot (PostgreSQL), with an empty read side, so the stores agree with each other:
    // the role exits non-zero, or it creates its schema and works like a fresh install.
    if let Some(pg) = &pg {
        let case = "tables missing at boot";
        stop(&ids());
        psql(
            &stores,
            pg,
            "DO $ct$ DECLARE r record; BEGIN FOR r IN SELECT schemaname, tablename FROM pg_tables WHERE schemaname NOT IN ('pg_catalog','information_schema') LOOP \
             EXECUTE format('ALTER TABLE %I.%I RENAME TO %I', r.schemaname, r.tablename, r.tablename || '_ct'); END LOOP; END $ct$",
        )?;
        if let Some(m) = &mongo {
            stores.exec(&m.name, &["mongosh", "--quiet", "--eval", "db.adminCommand({listDatabases:1}).databases.map(d=>d.name).filter(n=>!['admin','local','config'].includes(n)).forEach(n=>db.getSiblingDB(n).dropDatabase())"])?;
        }
        let rs = roles(cx.st)?;
        let mut deaths = Deaths::watch(cx.st)?;
        start_containers(&rs.iter().map(|r| r.1.clone()).collect::<Vec<_>>())?;
        let ok = ready(cx, Duration::from_secs(60)).await.is_ok();
        if ok {
            let name = format!("Frisch {tag}");
            let r = post(cx, "members/register-reader", json!({ "name": name, "email": format!("ct.fresh.{tag}@example.org") })).await;
            let start = Instant::now();
            let mut shown = false;
            while r.ok() && start.elapsed() < Duration::from_secs(60) && !shown {
                shown = all_rows(cx, "members/list-readers").await.iter().any(|x| x.get("name").and_then(Value::as_str) == Some(name.as_str()));
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if shown {
                info.push(format!("{case}: the roles created their schema and work like a fresh install"));
            } else {
                problems.push(format!("D4: {case}: the api reported ready, but a new reader (POST {}) never reached list-readers within 60 s: ready on a store it cannot use", r.status));
            }
        } else {
            for (n, c) in &rs {
                let codes = deaths.of(c)?;
                if codes.is_empty() || codes.iter().any(|c| *c != 78) {
                    problems.push(format!("D4: {case}: the {n} role neither became ready nor exited 78 within 60 s (exit codes {codes:?})"));
                } else {
                    info.push(format!("{case}: {n} exited {codes:?}"));
                }
            }
        }
    }
    Ok(verdict(problems, info))
}

fn esdb_token(command: &str) -> Option<String> {
    let mut it = command.split_whitespace();
    while let Some(a) = it.next() {
        if let Some(t) = a.strip_prefix("--api-token=") {
            return Some(t.to_string());
        }
        if a == "--api-token" {
            return it.next().map(String::from);
        }
    }
    None
}

// ---------------------------------------------------------------- the cursor moves while the subscription runs

/// Counts every write statement a read model's relations receive, a replayed no-op included.
struct WriteCounter {
    rels: Vec<String>,
    mongo: bool,
}

impl WriteCounter {
    fn install(cx: &Ctx<'_>, stores: &Stores, read_model: &str) -> Result<WriteCounter> {
        let rels: Vec<String> = matching(&stores.relations()?, read_model).into_iter().map(|r| r.0).collect();
        if rels.is_empty() {
            bail!("no collection or table for read model {read_model}");
        }
        match &stores.read {
            Some((_, Kind::Mongo)) => Ok(WriteCounter { rels, mongo: true }),
            Some((_, Kind::Postgres { .. })) => {
                let pg = pg_of(cx.st)?.ok_or_else(|| anyhow!("no postgres service"))?;
                psql(stores, &pg, "CREATE TABLE IF NOT EXISTS ct_writes (n bigint NOT NULL); INSERT INTO ct_writes SELECT 0 WHERE NOT EXISTS (SELECT 1 FROM ct_writes); CREATE OR REPLACE FUNCTION ct_count_write() RETURNS trigger AS $ct$ BEGIN UPDATE ct_writes SET n = n + 1; RETURN NULL; END $ct$ LANGUAGE plpgsql")?;
                for rel in &rels {
                    let (schema, table) = rel.split_once('.').unwrap_or(("public", rel));
                    psql(stores, &pg, &format!("DROP TRIGGER IF EXISTS ct_count_write ON \"{schema}\".\"{table}\"; CREATE TRIGGER ct_count_write BEFORE INSERT OR UPDATE OR DELETE ON \"{schema}\".\"{table}\" FOR EACH STATEMENT EXECUTE FUNCTION ct_count_write()"))?;
                }
                Ok(WriteCounter { rels, mongo: false })
            }
            None => bail!("no read store in the compose file"),
        }
    }

    fn count(&self, stores: &Stores) -> Result<u64> {
        if self.mongo {
            let list = self.rels.iter().map(|r| format!("'{r}'")).collect::<Vec<_>>().join(",");
            let v = stores.mongo(&format!(
                "let n=0; [{list}].forEach(r=>{{const [d,...c]=r.split('.'); const s=db.getSiblingDB(d).getCollection(c.join('.')).aggregate([{{$collStats:{{latencyStats:{{}}}}}}]).toArray(); s.forEach(x=>n+=Number(x.latencyStats.writes.ops))}}); print(JSON.stringify({{n}}))"
            ))?;
            return v["n"].as_u64().ok_or_else(|| anyhow!("no write count: {v}"));
        }
        let v = stores.psql("SELECT n FROM ct_writes")?;
        v.pointer("/0/n").and_then(Value::as_u64).ok_or_else(|| anyhow!("no write count: {v}"))
    }
}

/// 1002 section 7: a killed worker resumes from a cursor saved while it ran, not from where it started.
pub(super) async fn cursor_replay(cx: &Ctx<'_>) -> Result<Outcome> {
    const TITLES: usize = 150;
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    if !post(cx, "cataloging/catalog-title", title_body(&tag, 0)).await.ok() || wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push("harness: a normal title did not reach list-titles".into());
        return Ok(verdict(problems, info));
    }
    let counter = WriteCounter::install(cx, &stores, "titles")?;
    for k in 1..TITLES {
        let s = post(cx, "cataloging/catalog-title", title_body(&tag, k)).await;
        if !s.ok() {
            problems.push(format!("harness: catalog-title {k} answered {}: {}", s.status, s.raw));
            return Ok(verdict(problems, info));
        }
    }
    if wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n >= TITLES as u64, Duration::from_secs(120)).await.is_none() {
        problems.push(format!("harness: list-titles did not reach {TITLES} titles"));
        return Ok(verdict(problems, info));
    }
    // The cursor is saved at most every 100 ms (1001 M7): 5 quiet seconds leave nothing unsaved.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let w0 = counter.count(&stores)?;
    let runner = if stack::has_service(cx.st, "worker") { "worker" } else { "api" };
    let c = container(cx.st, runner)?;
    docker(&["kill", "-s", "KILL", &c])?;
    docker(&["start", &c])?;
    ready(cx, Duration::from_secs(180)).await?;
    tokio::time::sleep(Duration::from_secs(15)).await;
    let w1 = counter.count(&stores)?;
    let probe_title = format!("Nach dem Neustart {tag}");
    let mut b = title_body(&tag, TITLES + 1);
    b["title"] = json!(probe_title);
    post(cx, "cataloging/catalog-title", b).await;
    if !title_shown(cx, &probe_title, Duration::from_secs(60)).await {
        problems.push(format!("1002 section 7: 60 s after a SIGKILL of the {runner} a new title is not in list-titles"));
    }
    let replayed = w1.saturating_sub(w0);
    // A few events may fall in the last unsaved 100 ms; anything near the whole history is a cursor that never moved.
    let bound = (TITLES / 10) as u64;
    if replayed > bound {
        problems.push(format!(
            "1002 section 7: after a SIGKILL of the {runner} the titles relations got {replayed} writes with no new event ({TITLES} titles handled, at most {bound} allowed): the stored cursor did not move while the subscription ran"
        ));
    }
    info.push(format!("{} write statements on {} before the kill, {replayed} replayed after it", w0, counter.rels.join(", ")));
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- the count survives a crash loop

/// How long after a refusal a worker that lives on must have stored its count.
const COUNT_STORED: chrono::TimeDelta = chrono::TimeDelta::seconds(2);

/// Docker can hand on a line of the store's log late: reads until the refusals of the last worker are `want`, at
/// least for `quiet` (one more is a failure too) and at most for `limit`.
async fn all_refusals(want: usize, last_start: DateTime<Utc>, (quiet, limit): (Duration, Duration), mut read: impl FnMut() -> Result<Vec<DateTime<Utc>>>) -> Result<Vec<DateTime<Utc>>> {
    let start = Instant::now();
    loop {
        let all = read()?;
        let last = all.iter().filter(|t| **t >= last_start).count();
        if start.elapsed() >= limit || (last == want && start.elapsed() >= quiet) {
            return Ok(all);
        }
        tokio::time::sleep(quiet / 5).await;
    }
}

/// How long the log is read after a halt: at least, and at most when the refusals are not 3.
pub(super) const HALT_WATCHED: (Duration, Duration) = (Duration::from_secs(20), Duration::from_secs(30));

/// How often the store refused the row up to the moment the halt was seen, and after it.
pub(super) async fn refusals_around_halt(seen: DateTime<Utc>, wait: (Duration, Duration), read: impl FnMut() -> Result<Vec<DateTime<Utc>>>) -> Result<(usize, usize)> {
    let all = all_refusals(3, DateTime::<Utc>::MIN_UTC, wait, read).await?;
    let before = all.iter().filter(|t| **t <= seen).count();
    Ok((before, all.len() - before))
}

/// `halt-counting`: three real failures halt, a try that met a dead store is none. `attempts`: of the halted entry.
pub(super) fn halt_counting_problems(halted: bool, (before, after): (usize, usize), outages: usize, attempts: Option<u64>) -> Vec<String> {
    let mut problems = Vec::new();
    let real = before + after;
    if !halted {
        problems.push(format!("F2: {real} real failures, no halt in /health/subscriptions 60 s after the third: a transient failure reset the count, or nothing halts"));
    } else if before < 3 {
        problems.push(format!("F2: the subscription halted after {before} real failures and {outages} store outages: a transient failure counted as an attempt"));
    } else if attempts != Some(3) {
        problems.push(format!(
            "F2: the halt came with the third real failure, but its entry reads attempts {} after 3 real failures and {outages} store outages, expected 3 (tries that met a dead store are counted as attempts)",
            attempts.map_or_else(|| "null".into(), |a| a.to_string())
        ));
    }
    if real > 3 {
        problems.push(format!("F2: the store refused the row {real} times, expected exactly 3 real attempts before the halt (and none after it)"));
    }
    problems
}

/// `halt-durable`: no try after the halt, also not by a restarted worker.
fn halt_durable_problems(after: usize) -> Vec<String> {
    if after == 0 {
        return vec![];
    }
    vec![format!("D5: after the halt and the restart the store refused the row {after} more times: the halted subscription was tried again (store the halt and its count)")]
}

/// The refusals of each worker, by the moments the workers were started.
fn by_worker(refusals: &[DateTime<Utc>], starts: &[DateTime<Utc>]) -> Vec<Vec<DateTime<Utc>>> {
    let end = |k: usize| starts.get(k + 1).copied().unwrap_or(DateTime::<Utc>::MAX_UTC);
    (0..starts.len()).map(|k| refusals.iter().copied().filter(|t| *t >= starts[k] && *t < end(k)).collect()).collect()
}

/// One worker of `crash-count`, from its start to the moment the store had answered everything it left behind.
struct Life {
    refused: Vec<DateTime<Utc>>,
    /// The count /health/subscriptions showed before the kill, and the stored one after the death.
    shown: u64,
    stored: u64,
    killed: DateTime<Utc>,
    dead: DateTime<Utc>,
}

/// Every refusal a worker lived to see counts once and no other, the third halts. The stored count decides about
/// a refusal so short before the death that the worker may not have stored it. `last`: what the last worker met.
fn crash_count_problems(lives: &[Life], last: usize, halt_attempts: Option<u64>) -> Vec<String> {
    let mut problems = Vec::new();
    let mut counted = 0;
    for (k, l) in lives.iter().enumerate() {
        let k = k + 1;
        let seen: Vec<&DateTime<Utc>> = l.refused.iter().filter(|t| **t <= l.dead).collect();
        let met = seen.len() as u64;
        // A next try begins only after the count of the one before is stored, so only the last can be in doubt.
        let doubt = seen.last().is_some_and(|t| **t + COUNT_STORED > l.killed);
        let sure = met - u64::from(doubt);
        if l.stored < l.shown.max(counted + sure) {
            problems.push(format!(
                "1002 section 12: worker {k} began with count {counted}, met {met} real failures ({sure} of them it must have counted) and showed count {}, but count {} is stored after its death: a count was lost or forgiven",
                l.shown, l.stored
            ));
        }
        if l.stored > counted + met {
            problems.push(format!("1002 section 12: worker {k} began with count {counted} and met {met} real failures, but count {} is stored after its death: something else counted", l.stored));
        }
        counted = l.stored;
    }
    if halt_attempts != Some(3) {
        problems.push(format!("1002 section 12: the halt reads attempts {halt_attempts:?}, expected 3"));
    }
    if counted + last as u64 != 3 {
        problems.push(format!("1002 section 12: the last worker began with the stored count {counted} and halted after {last} more real failures, expected {}", 3u64.saturating_sub(counted)));
    }
    problems
}

/// 1002 section 12: a worker killed after each real failure still halts on the third, nothing forgives the count.
pub(super) async fn crash_count(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let token = format!("ct-crash-{tag}");
    if !stack::has_service(cx.st, "worker") {
        problems.push("D1: no worker service, so nothing can read the stored count while the worker is dead".into());
        return Ok(verdict(problems, info));
    }
    let poison = RowPoison::install(&stores, cx.st, "titles", &token, true)?;
    let store = container(cx.st, poison.store_service())?;
    if !post(cx, "cataloging/catalog-title", title_body(&tag, 0)).await.ok() || wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push("harness: with the constraint in place a normal title does not reach list-titles".into());
        return Ok(verdict(problems, info));
    }
    let since = now_stamp();
    let mut starts = vec![Utc::now()];
    let mut b = title_body(&tag, 1);
    b["title"] = json!(token);
    let sent = post(cx, "cataloging/catalog-title", b).await;
    if !sent.ok() {
        problems.push(format!("harness: the poison title was refused ({}: {})", sent.status, sent.raw));
        return Ok(verdict(problems, info));
    }
    let c = container(cx.st, "worker")?;
    let mut lives: Vec<Life> = Vec::new();
    for k in 1..=2usize {
        let counted = lives.last().map_or(0, |l| l.stored);
        // Crash only once /health shows the stored count, read from the store (1002 section 3).
        let want = (counted + 1).min(3);
        let start = Instant::now();
        let mut shown = stored_count(cx, Duration::from_secs(10)).await?;
        while start.elapsed() < Duration::from_secs(60) && shown < want {
            tokio::time::sleep(Duration::from_millis(200)).await;
            shown = stored_count(cx, Duration::from_secs(10)).await?;
        }
        if shown < want {
            problems.push(format!("1002 sections 1, 3 and 12: worker {k} began with count {counted}, but within 60 s no subscription shows attempts {want} in /health/subscriptions ({} refusals in all)", poison.refusals(&store, &since)));
        }
        let killed = Utc::now();
        docker(&["kill", "-s", "KILL", &c])?;
        let dead = death(&c).await?;
        // A try on its way at the kill is refused after the death: let it end, or the next worker seems to have met it.
        poison.settled(&stores).await?;
        let stored = stored_count(cx, Duration::from_secs(30)).await?;
        lives.push(Life { refused: vec![], shown, stored, killed, dead });
        starts.push(Utc::now());
        docker(&["start", &c])?;
        ready(cx, Duration::from_secs(180)).await?;
    }
    let halt = wait_halt(cx, Duration::from_secs(120), |_| true).await;
    let want = 3 - lives.last().map_or(0, |l| l.stored.min(3)) as usize;
    let all = all_refusals(want, starts[2], (Duration::from_secs(5), Duration::from_secs(30)), || poison.refusal_times(&store, &since)).await?;
    let mut refused = by_worker(&all, &starts);
    let last = refused.pop().map_or(0, |r| r.len());
    for (l, r) in lives.iter_mut().zip(refused) {
        l.refused = r;
    }
    for (k, l) in lives.iter().enumerate() {
        let ms = |t: &DateTime<Utc>| (*t - l.killed).num_milliseconds();
        info.push(format!(
            "worker {}: refusals at {:?} ms from its kill, dead at {} ms, count {} shown before and {} stored after",
            k + 1,
            l.refused.iter().map(ms).collect::<Vec<_>>(),
            ms(&l.dead),
            l.shown,
            l.stored
        ));
    }
    match halt {
        None => problems.push(format!(
            "1002 section 12: two SIGKILLs of the worker, each after a real failure, and no halt within 120 s ({last} refusals after the second): the stored count was lost or forgiven"
        )),
        Some(e) => {
            info.push(format!("the last worker met {last} refusals and halted: {e}"));
            problems.extend(crash_count_problems(&lives, last, e.get("attempts").and_then(Value::as_u64)));
        }
    }
    poison.remove(&stores)?;
    Ok(verdict(problems, info))
}

/// The highest count in /health/subscriptions; no answer is an error, never a count of 0.
async fn stored_count(cx: &Ctx<'_>, timeout: Duration) -> Result<u64> {
    let start = Instant::now();
    loop {
        if let Some((200, body, _)) = get_json(cx, "health/subscriptions", Duration::from_secs(5)).await {
            if let Some(list) = body.get("subscriptions").and_then(Value::as_array) {
                return Ok(list.iter().filter_map(|e| e.get("attempts").and_then(Value::as_u64)).max().unwrap_or(0));
            }
        }
        if start.elapsed() > timeout {
            bail!("/health/subscriptions gave no list within {} s", timeout.as_secs());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// When a killed container ended.
async fn death(c: &str) -> Result<DateTime<Utc>> {
    let start = Instant::now();
    loop {
        let state = inspect(c, "{{.State.Running}} {{.State.FinishedAt}}");
        if let Some(at) = state.strip_prefix("false ") {
            return Ok(DateTime::parse_from_rfc3339(at).with_context(|| format!("no end of {c}: {state}"))?.to_utc());
        }
        if start.elapsed() > Duration::from_secs(60) {
            bail!("container {c} still runs 60 s after a SIGKILL ({state})");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ---------------------------------------------------------------- the stuck event, not the last failing one

/// Two titles of one projection fail, the later one recovers: the status must still name the earlier, stuck one.
pub(super) async fn halt_event(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let token = format!("ct-stuck-{tag}");
    let (only_a, b_title) = (format!("{token}-a"), format!("{token}-b"));
    // A holds the token as title and its own mark as authors, B the token as authors: one token refuses both.
    let mut a = title_body(&tag, 1);
    a["title"] = json!(token);
    a["authors"] = json!(only_a);
    let mut b = title_body(&tag, 2);
    b["title"] = json!(b_title);
    b["authors"] = json!(token);
    let poison = RowPoison::install(&stores, cx.st, "titles", &token, true)?;
    let store = container(cx.st, poison.store_service())?;
    let first = post(cx, "cataloging/catalog-title", title_body(&tag, 0)).await;
    if !first.ok() || wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push(format!("harness: with the constraint in place a normal title does not reach the read side ({}: {})", first.status, first.raw));
        return Ok(verdict(problems, info));
    }
    let s = post(cx, "cataloging/catalog-title", a).await;
    if !s.ok() {
        problems.push(format!("harness: the first poisoned title was refused ({}: {})", s.status, s.raw));
        return Ok(verdict(problems, info));
    }
    // The first sign of trouble names A: B does not exist yet.
    let start = Instant::now();
    let mut stuck = None;
    while start.elapsed() < Duration::from_secs(60) && stuck.is_none() {
        stuck = subscriptions(cx).await.into_iter().find(|e| e.get("state").and_then(Value::as_str).is_some_and(|x| x != "running"));
        if stuck.is_none() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    let Some(stuck) = stuck else {
        problems.push("1002 section 1: 60 s after an event the titles projection cannot store no subscription shows retrying or halted".into());
        return Ok(verdict(problems, info));
    };
    let id = sid(&stuck);
    let ev_a = stuck.pointer("/event/id").and_then(Value::as_str).unwrap_or("").to_string();
    info.push(format!("A stuck: {stuck}"));
    let since = now_stamp();
    let s = post(cx, "cataloging/catalog-title", b).await;
    if !s.ok() {
        problems.push(format!("harness: the second poisoned title was refused ({}: {})", s.status, s.raw));
        return Ok(verdict(problems, info));
    }
    // A target with parallel lanes tries B while A is stuck; a serial one never reaches it.
    let start = Instant::now();
    let mut b_failed = false;
    while start.elapsed() < Duration::from_secs(20) && !b_failed {
        b_failed = poison.refused_rows(&store, &since, &b_title) > 0;
        if !b_failed {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    poison.retarget(&stores, &only_a, true)?;
    let b_shown = title_shown(cx, &b_title, Duration::from_secs(60)).await;
    info.push(format!(
        "B {} while A was stuck; B {} list-titles once only A was refused",
        if b_failed { "failed" } else { "was not tried" },
        if b_shown { "reached" } else { "did not reach" }
    ));
    // A is still refused: the status has to name A, whatever B did.
    let start = Instant::now();
    let mut wrong = None;
    let mut last = Value::Null;
    while start.elapsed() < Duration::from_secs(15) {
        let entry = subscriptions(cx).await.into_iter().find(|e| sid(e) == id).unwrap_or(Value::Null);
        let state = entry.get("state").and_then(Value::as_str).unwrap_or("");
        let ev = entry.pointer("/event/id").and_then(Value::as_str).unwrap_or("");
        if wrong.is_none() && (state == "running" || ev != ev_a) {
            wrong = Some(format!("{id} reads {entry} while it is stuck on event {ev_a}"));
        }
        if let Some((200, body, raw)) = get_json(cx, "health", Duration::from_secs(5)).await {
            let status = body.pointer("/status/subscriptions").and_then(Value::as_str).unwrap_or("");
            let named = body.get("haltedSubscriptions").and_then(Value::as_array).into_iter().flatten().any(|e| sid(e) == id && e.pointer("/event/id").and_then(Value::as_str) == Some(ev_a.as_str()));
            if wrong.is_none() && state == "halted" && (status != "HALTED" || !named) {
                wrong = Some(format!("/health reads status.subscriptions {status:?} without {id} halted on {ev_a}: {}", brief(&raw, 300)));
            }
        }
        last = entry;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if let Some(w) = wrong {
        problems.push(format!("1002 sections 2 and 3: once the later title {} the status names another event or none: {w}", if b_shown { "was stored" } else { "stopped failing" }));
    }
    if last.get("state").and_then(Value::as_str) != Some("halted") {
        problems.push(format!("1002 section 2: 15 s after B stopped failing, {id} is not halted on A: {last}"));
    }
    // A later key C halts too: /health and `ops status` must still name A, the oldest halted event.
    let c_title = format!("{token}-c");
    let mut c = title_body(&tag, 3);
    c["title"] = json!(c_title);
    c["authors"] = json!(only_a);
    let since = now_stamp();
    post(cx, "cataloging/catalog-title", c).await;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(40) && poison.refused_rows(&store, &since, &c_title) < 3 {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    info.push(format!("C refused {} times", poison.refused_rows(&store, &since, &c_title)));
    tokio::time::sleep(Duration::from_secs(3)).await;
    let names_a = |e: &Value| e.pointer("/event/id").and_then(Value::as_str) == Some(ev_a.as_str());
    if let Some((200, body, raw)) = get_json(cx, "health", Duration::from_secs(5)).await {
        let mine: Vec<&Value> = body.get("haltedSubscriptions").and_then(Value::as_array).into_iter().flatten().filter(|e| sid(e) == id).collect();
        if mine.is_empty() || !mine.iter().all(|e| names_a(e)) {
            problems.push(format!("1002 section 3: with A and a later C both halted, /health does not name the oldest halted event {ev_a}: {}", brief(&raw, 400)));
        }
    }
    let o = ops(cx, &["status"]);
    if let Some(j) = o.json.as_ref() {
        let mine: Vec<&Value> = j.get("haltedSubscriptions").and_then(Value::as_array).into_iter().flatten().filter(|e| sid(e) == id).collect();
        if mine.is_empty() || !mine.iter().all(|e| names_a(e)) {
            problems.push(format!("1001 M16: with A and a later C both halted, `ops status` does not name the oldest halted event {ev_a}, so `ops skip` would pass over the wrong one: {}", brief(&o.text, 400)));
        }
    }
    poison.remove(&stores)?;
    Ok(verdict(problems, info))
}

/// Whether a row of `list` has `field` equal to `value`.
async fn row_shown(cx: &Ctx<'_>, list: &str, field: &str, value: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if all_rows(cx, list).await.iter().any(|r| r.get(field).and_then(Value::as_str) == Some(value)) {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// After the cause is fixed and the app restarted: the halt stays (1002 section 12), `ops retry` resumes it
/// within 10 s (1001 M16). True when the row it stopped on shows in the end.
pub(super) async fn retry_after_fix(cx: &Ctx<'_>, list: &str, field: &str, value: &str, problems: &mut Vec<String>, info: &mut Vec<String>) -> bool {
    let halted = halted_subscriptions(cx).await.unwrap_or_default();
    if halted.is_empty() {
        problems.push("1002 section 12: after the fix and a restart no subscription is halted any more: the restart cleared the halt".into());
    }
    if row_shown(cx, list, field, value, Duration::from_secs(15)).await {
        problems.push(format!("1002 section 12: the fix and a restart alone resumed the halted subscription ({list} shows the row it stopped on without `ops retry`)"));
        return true;
    }
    let Some(id) = halted.first().map(sid) else {
        return false;
    };
    if !repair(cx, &["retry", &id], problems, info) {
        return false;
    }
    let shown = row_shown(cx, list, field, value, Duration::from_secs(60)).await;
    if !shown {
        problems.push(format!("1002 section 2: 60 s after the fix and `ops retry {id}` {list} still lacks the row it stopped on (resume within 10 s, 1001 M16; or the event was skipped)"));
    }
    shown
}

// ---------------------------------------------------------------- D5: durable halts, ops for subscriptions

pub(super) async fn halt_durable(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let token = format!("ct-slow-{tag}");
    let poison = RowPoison::install(&stores, cx.st, "titles", &token, true)?;
    let store = container(cx.st, poison.store_service())?;
    let first = post(cx, "cataloging/catalog-title", title_body(&tag, 0)).await;
    if !first.ok() || wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push(format!("harness: with the constraint in place a normal title does not reach the read side ({}: {})", first.status, first.raw));
        return Ok(verdict(problems, info));
    }
    let since = now_stamp();
    let mut b = title_body(&tag, 1);
    b["title"] = json!(token);
    let s = post(cx, "cataloging/catalog-title", b).await;
    if !s.ok() {
        problems.push(format!("harness: the poison title was refused ({}: {})", s.status, s.raw));
        return Ok(verdict(problems, info));
    }
    let Some(entry) = wait_halt(cx, Duration::from_secs(150), |_| true).await else {
        problems.push(format!("1002 section 2: no halt within 150 s of an event the titles projection cannot store: {}", subscriptions(cx).await.iter().map(state).collect::<Vec<_>>().join("; ")));
        return Ok(verdict(problems, info));
    };
    let halt_seen = Utc::now();
    let id = sid(&entry);
    let ev = entry.pointer("/event/id").and_then(Value::as_str).unwrap_or("").to_string();
    info.push(format!("halted: {entry}"));
    ops_status(cx, true, &[("haltedSubscriptions", id.as_str())], &mut problems, &mut info);
    let alive = ops(cx, &["status", "--alive"]);
    if !alive.missing && alive.code != 0 {
        problems.push(format!("D5: `ops status --alive` exited {} while the worker runs (a halt must never fail liveness): {}", alive.code, alive.text));
    }
    if !alive.missing && !alive.json.as_ref().is_some_and(|j| j.get("alive") == Some(&json!(true)) && j.get("beat").and_then(Value::as_str).is_some()) {
        problems.push(format!("1001 M16: `ops status --alive` printed {}, expected {{\"alive\": true, \"beat\": <ISO 8601>}}", alive.text));
    }
    // The refusals 1001 M16 fixes: an unknown id, a skip of another event, wrong arguments.
    refused(cx, &["retry", "ct_no_such_subscription_1"], 2, Some("UNKNOWN_SUBSCRIPTION"), &mut problems);
    refused(cx, &["skip", &id, "ct-not-the-halted-event"], 1, Some("WRONG_EVENT"), &mut problems);
    refused(cx, &["retry"], 64, None, &mut problems);
    // A restart of both roles keeps the halt and its count: no new attempt.
    let ids: Vec<String> = roles(cx.st)?.into_iter().map(|r| r.1).collect();
    let mut args = vec!["restart"];
    args.extend(ids.iter().map(String::as_str));
    docker(&args)?;
    ready(cx, Duration::from_secs(180)).await?;
    let start = Instant::now();
    let mut kept = false;
    while start.elapsed() < Duration::from_secs(60) && !kept {
        if let Some((200, body, _)) = get_json(cx, "health", Duration::from_secs(5)).await {
            kept = body.get("haltedSubscriptions").and_then(Value::as_array).into_iter().flatten().any(|e| sid(e) == id && e.pointer("/event/id").and_then(Value::as_str) == Some(ev.as_str()));
        }
        if !kept {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    if !kept {
        problems.push(format!("D5: after a restart of api and worker /health no longer lists the halt of {id} at event {ev}: a restart cleared it"));
    }
    let (before, after) = refusals_around_halt(halt_seen, HALT_WATCHED, || poison.refusal_times(&store, &since)).await?;
    problems.extend(halt_durable_problems(after));
    info.push(format!("the store refused the row {before} times before the halt showed, {after} times after it"));
    // The fix, then `ops retry`.
    poison.remove(&stores)?;
    if repair(cx, &["retry", &id], &mut problems, &mut info) {
        if !title_shown(cx, &token, Duration::from_secs(60)).await {
            problems.push(format!("D5: 60 s after the fix and `ops retry {id}`, with no event written since the halt, the title it halted on is still not in list-titles (the worker resumes a cleared halt within 10 s, 1001 M16)"));
        }
        refused(cx, &["retry", &id], 1, Some("NOT_HALTED"), &mut problems);
        tokio::time::sleep(Duration::from_secs(2)).await;
        ops_status(cx, false, &[], &mut problems, &mut info);
    }
    // `ops skip`: the event is passed over, the ones after it are applied.
    let token2 = format!("ct-skip-{tag}");
    let poison2 = RowPoison::install(&stores, cx.st, "titles", &token2, false)?;
    let mut b = title_body(&tag, 2);
    b["title"] = json!(token2);
    post(cx, "cataloging/catalog-title", b).await;
    let after = format!("Nach dem Gift {tag}");
    let mut b = title_body(&tag, 3);
    b["title"] = json!(after);
    post(cx, "cataloging/catalog-title", b).await;
    match wait_halt(cx, Duration::from_secs(120), |e| sid(e) == id).await {
        None => problems.push(format!("1002 section 2: {id} did not halt again on a second poisoned title within 120 s")),
        Some(e2) => {
            let ev2 = e2.pointer("/event/id").and_then(Value::as_str).unwrap_or("").to_string();
            if repair(cx, &["skip", &id, &ev2], &mut problems, &mut info) {
                if !title_shown(cx, &after, Duration::from_secs(60)).await {
                    problems.push(format!("D5: 60 s after `ops skip {id} {ev2}` the title written after the skipped one is not in list-titles (resume within 10 s, 1001 M16)"));
                }
                if title_shown(cx, &token2, Duration::from_secs(1)).await {
                    problems.push("D5: the skipped event was applied".into());
                }
                let still = halted_subscriptions(cx).await.unwrap_or_default();
                if !still.is_empty() {
                    problems.push(format!("D5: after `ops skip` a halt is still listed: {}", Value::Array(still)));
                }
                ops_status(cx, false, &[], &mut problems, &mut info);
            }
        }
    }
    poison2.remove(&stores)?;
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- D5: process manager instances

/// An overdue loan for the poisoned reader, returned at once: its fine cannot be charged, and the return
/// waits in the instance's inbox. The haltedProcesses entry naming the loan, checked against D10.
async fn halt_instance(cx: &Ctx<'_>, t: &Tap, copy: &str, token: &str, tag: &str, problems: &mut Vec<String>) -> Option<(String, Value)> {
    let s = post(cx, "circulation/check-out-copy", overdue_checkout(copy, token, &format!("ct.{tag}.{copy}@example.org"))).await;
    if !s.ok() {
        problems.push(format!("check-out answered {}: {}", s.status, s.raw));
        return None;
    }
    let (c, tk) = (copy.to_string(), token.to_string());
    if !wait_feed(&t.feed, Duration::from_secs(120), move |f| chain(f, &c, &tk).0[2] >= 1).await {
        problems.push("a poisoned loan never turned overdue within 120 s".into());
        return None;
    }
    let loan = chain(&t.feed.lock().unwrap(), copy, token).1.first().cloned()?;
    let ret = post(cx, "circulation/return-loan", json!({ "id": loan, "returnedOn": "2026-01-10" })).await;
    if !ret.ok() {
        problems.push(format!("return-loan answered {}: {}", ret.status, ret.raw));
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(120) {
        if let Some((200, body, _)) = get_json(cx, "health", Duration::from_secs(5)).await {
            if let Some(e) = body.get("haltedProcesses").and_then(Value::as_array).into_iter().flatten().find(|e| e.to_string().contains(&loan)) {
                if let Err(x) = halted_process_entry(e) {
                    problems.push(format!("D10: haltedProcesses entry in the wrong shape ({x}): {e}"));
                }
                if e.get("attempts").and_then(Value::as_u64) != Some(3) {
                    problems.push(format!("F4: the halted instance reads attempts {:?}, expected 3: {e}", e.get("attempts")));
                }
                if body.pointer("/status/processes").and_then(Value::as_str) != Some("HALTED") {
                    problems.push(format!("D10: with a halted instance /health status.processes is {:?}", body.pointer("/status/processes")));
                }
                return Some((loan, e.clone()));
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let h = get_json(cx, "health", Duration::from_secs(5)).await.map(|x| brief(&x.2, 400)).unwrap_or_default();
    problems.push(format!("D10/F4: 120 s after its fine began to fail, /health haltedProcesses names no instance of loan {loan}: {h}"));
    None
}

fn shelved(t: &Tap, copy: &str) -> bool {
    t.feed.lock().unwrap().count("copy-shelved", |e| e.agg_id == copy) > 0
}

async fn halted_instance(cx: &Ctx<'_>, instance: &str) -> Option<Value> {
    let (_, body, _) = get_json(cx, "health", Duration::from_secs(5)).await?;
    body.get("haltedProcesses").and_then(Value::as_array)?.iter().find(|e| e.get("instance").and_then(Value::as_str) == Some(instance)).cloned()
}

pub(super) async fn pm_repair(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let t = tap(cx);
    let readers = active_readers(cx, &tag, 1, &mut problems).await;
    let copy_ids = copies(cx, &tag, 3, &mut problems).await;
    if readers.is_empty() || copy_ids.len() < 3 {
        t.close().await;
        return Ok(verdict(problems, info));
    }
    settle(&t.feed, Duration::from_secs(30), |f| f.log.len() >= 5).await;
    let s = post(cx, "circulation/check-out-copy", overdue_checkout(&copy_ids[0], &readers[0], &format!("ct.{tag}.0@example.org"))).await;
    let (c0, r0) = (copy_ids[0].clone(), readers[0].clone());
    if !s.ok() || !wait_feed(&t.feed, Duration::from_secs(120), move |f| chain(f, &c0, &r0).0.iter().all(|n| *n >= 1)).await {
        problems.push(format!("the baseline loan did not run its chain within 120 s ({})", s.status));
        t.close().await;
        return Ok(verdict(problems, info));
    }
    let token = format!("ct-pmr-{tag}");
    let mut poison = match EventPoison::install(cx, &stores, "fine-charged", &token).await {
        Ok(p) => p,
        Err(e) => {
            t.close().await;
            return Ok(skip(&format!("no store-side way to refuse one event here: {e:#}")));
        }
    };
    let since = now_stamp();
    let Some((loan_a, entry_a)) = halt_instance(cx, &t, &copy_ids[1], &token, &tag, &mut problems).await else {
        t.close().await;
        return Ok(verdict(problems, info));
    };
    let pm = sid(&entry_a);
    let inst_a = entry_a.get("instance").and_then(Value::as_str).unwrap_or("").to_string();
    info.push(format!("halted instance: {entry_a}"));
    ops_status(cx, true, &[("haltedProcesses", inst_a.as_str())], &mut problems, &mut info);
    // A restart keeps the instance halted and its inbox waiting.
    let ids: Vec<String> = roles(cx.st)?.into_iter().map(|r| r.1).collect();
    let mut args = vec!["restart"];
    args.extend(ids.iter().map(String::as_str));
    docker(&args)?;
    ready(cx, Duration::from_secs(180)).await?;
    let start = Instant::now();
    let mut kept = None;
    while start.elapsed() < Duration::from_secs(60) && kept.is_none() {
        kept = halted_instance(cx, &inst_a).await;
        if kept.is_none() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    if kept.is_none() {
        problems.push(format!("D5: after a restart of api and worker /health haltedProcesses no longer names instance {inst_a}: a restart cleared the halt"));
    }
    tokio::time::sleep(Duration::from_secs(15)).await;
    if shelved(&t, &copy_ids[1]) {
        problems.push("D5: after the restart the copy was shelved although the fine before it never went out: the inbox was passed over".into());
    }
    if let Some(r) = poison.refusals(cx, &since) {
        if r.len() > 3 {
            problems.push(format!("D5: the store refused the fine {} times, the restart tried the halted instance again", r.len()));
        }
    }
    // retry-instance: after the fix the command goes out, then the inbox in order.
    let lifted = poison.remove(&stores)?;
    let since_retry = kept.as_ref().and_then(|e| e.get("since").and_then(Value::as_str)).unwrap_or("").to_string();
    if repair(cx, &["retry-instance", &pm, &inst_a], &mut problems, &mut info) {
        if lifted {
            let (c1, l1) = (copy_ids[1].clone(), loan_a.clone());
            let done = wait_feed(&t.feed, Duration::from_secs(120), move |f| f.count("copy-shelved", |e| e.agg_id == c1) > 0 && f.count("fine-charged", |e| has_string(&e.payload, &l1)) > 0).await;
            let f = t.feed.lock().unwrap();
            let at = |want: &str, pred: &dyn Fn(&Ev) -> bool| f.log.iter().position(|e| label_is(&e.label, want) && pred(e));
            let fine = at("fine-charged", &|e| has_string(&e.payload, &loan_a));
            let shelf = at("copy-shelved", &|e| e.agg_id == copy_ids[1]);
            if !done {
                problems.push(format!("D5: 120 s after the fix and `ops retry-instance {pm} {inst_a}`: fine charged {}, copy shelved {} (the events that arrived while halted must be replayed)", fine.is_some(), shelf.is_some()));
            } else if fine > shelf {
                problems.push("D5: after retry-instance the copy was shelved before the fine was charged: the inbox overtook the failed command".into());
            }
        } else {
            info.push("EventSourcingDB keeps a registered event schema for good, so the failure cannot be lifted: retry-instance must try again and halt again".into());
            let start = Instant::now();
            let mut again = None;
            while start.elapsed() < Duration::from_secs(90) {
                again = halted_instance(cx, &inst_a).await.filter(|e| e.get("since").and_then(Value::as_str).is_some_and(|s| s != since_retry));
                if again.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if again.is_none() {
                problems.push(format!("D5: 90 s after `ops retry-instance {pm} {inst_a}` with the failure still in place the instance did not halt again (since unchanged): it was not tried again"));
            }
            if shelved(&t, &copy_ids[1]) {
                problems.push("D5: after retry-instance the copy was shelved while the fine still fails".into());
            }
        }
    }
    // skip-instance: the failing command is dropped and the inbox goes on.
    if lifted {
        poison = EventPoison::install(cx, &stores, "fine-charged", &token).await?;
    }
    if let Some((loan_b, entry_b)) = halt_instance(cx, &t, &copy_ids[2], &token, &tag, &mut problems).await {
        let inst_b = entry_b.get("instance").and_then(Value::as_str).unwrap_or("").to_string();
        let cmd = entry_b.pointer("/command/id").or_else(|| entry_b.pointer("/event/id")).and_then(Value::as_str).unwrap_or("").to_string();
        if repair(cx, &["skip-instance", &pm, &inst_b, &cmd], &mut problems, &mut info) {
            let c2 = copy_ids[2].clone();
            if !wait_feed(&t.feed, Duration::from_secs(90), move |f| f.count("copy-shelved", |e| e.agg_id == c2) > 0).await {
                problems.push(format!("D5: 90 s after `ops skip-instance {pm} {inst_b} {cmd}` the copy is not shelved: the instance did not go on with its inbox"));
            }
            if t.feed.lock().unwrap().count("fine-charged", |e| has_string(&e.payload, &loan_b)) > 0 {
                problems.push("harness: the skipped fine was charged, the constraint did not hold".into());
            }
            if halted_instance(cx, &inst_b).await.is_some() {
                problems.push(format!("D5: after skip-instance /health still lists instance {inst_b}"));
            }
        }
    }
    let _ = poison.remove(&stores);
    let feed = t.close().await;
    feed_problems(&feed.lock().unwrap(), &mut problems);
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- D7: events the app did not write

/// The same keys at every level (an envelope stays one), every leaf of another JSON type.
fn mangle(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), mangle(x))).collect()),
        Value::String(_) => json!(12345),
        Value::Number(_) => json!("ct-not-a-number"),
        Value::Bool(_) => json!("ct-not-a-boolean"),
        _ => json!(12345),
    }
}

async fn esdb_write(cx: &Ctx<'_>, e: &Esdb, event: Value) -> Result<std::result::Result<String, String>> {
    let r = cx.api.client.post(format!("{}/api/v1/write-events", e.base)).bearer_auth(&e.token).header("content-type", "application/json").body(json!({ "events": [event] }).to_string()).send().await?;
    let status = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    if status != 200 {
        return Ok(Err(format!("{status}: {}", brief(&text, 200))));
    }
    let id = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.as_array().and_then(|a| a.first().cloned()).or(Some(v)))
        .and_then(|v| v.get("id").and_then(Value::as_str).map(String::from))
        .unwrap_or_default();
    Ok(Ok(id))
}

pub(super) async fn foreign_events(cx: &Ctx<'_>) -> Result<Outcome> {
    let Some(e) = esdb_of(cx.st)? else {
        return Ok(skip(
            "PostgreSQL event store: an event behind the app's back needs each generator's table layout (columns, payload encoding, per-subject playheads); only the app writes it, so no black-box way exists",
        ));
    };
    reset(cx).await?;
    let e = esdb_of(cx.st)?.unwrap_or(e);
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    if !post(cx, "cataloging/catalog-title", title_body(&tag, 0)).await.ok() || wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push("harness: a normal title did not reach list-titles".into());
        return Ok(verdict(problems, info));
    }
    let r = cx.api.client.post(format!("{}/api/v1/read-events", e.base)).bearer_auth(&e.token).header("content-type", "application/json").body(json!({ "subject": "/", "options": { "recursive": true } }).to_string()).send().await?;
    let text = r.text().await?;
    let model = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v.get("payload").cloned())
        .find(|p| p.get("type").and_then(Value::as_str).is_some_and(|t| label_is(&label(t), "title-cataloged")));
    let Some(model) = model else {
        problems.push(format!("harness: no title-cataloged event in the store: {}", brief(&text, 200)));
        return Ok(verdict(problems, info));
    };
    let ty = model["type"].as_str().unwrap_or("").to_string();
    let source = model["source"].as_str().unwrap_or("").to_string();
    let subject = model["subject"].as_str().unwrap_or("/").to_string();
    let parent = subject.rsplit_once('/').map(|x| x.0).filter(|p| !p.is_empty()).unwrap_or("").to_string();
    let unknown_type = match ty.rsplit_once('.') {
        Some((p, _)) => format!("{p}.ct-unhandled"),
        None => "ct-unhandled".into(),
    };
    // An event of a type no handler takes: passed over, every subscription goes on.
    match esdb_write(cx, &e, json!({ "source": source, "subject": format!("{parent}/ct-unhandled-{tag}"), "type": unknown_type, "data": { "note": "ct" } })).await? {
        Err(x) => problems.push(format!("harness: the store refused the unhandled event: {x}")),
        Ok(id) => info.push(format!("wrote {unknown_type} as event {id}")),
    }
    for x in probe(cx, &tag, 1, true).await {
        problems.push(format!("D7: after an event of a type no handler takes: {x}"));
    }
    let h = halted_subscriptions(cx).await.unwrap_or_default();
    if !h.is_empty() {
        problems.push(format!("D7: an event of a type no handler takes halted a subscription (it is passed over): {}", Value::Array(h)));
        return Ok(verdict(problems, info));
    }
    // A handled type that cannot be decoded: an attempt, 3 halt; nothing stored or acted on.
    let titles = total(cx, "cataloging/list-titles?pageSize=1").await;
    let copies_n = total(cx, "circulation/search-catalog?pageSize=1").await;
    let bad = mangle(model.get("data").unwrap_or(&Value::Null));
    match esdb_write(cx, &e, json!({ "source": source, "subject": format!("{parent}/ct-bad-{tag}"), "type": ty, "data": bad })).await? {
        Err(x) => info.push(format!("the store refused a title-cataloged event with wrongly typed fields ({x}): a registered event schema holds the rule at the store")),
        Ok(bad_id) => {
            let first = wait_halt(cx, Duration::from_secs(120), |_| true).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
            let halted = halted_subscriptions(cx).await.unwrap_or_default();
            if first.is_none() || halted.is_empty() {
                problems.push(format!(
                    "D7: 120 s after a title-cataloged event whose fields have the wrong JSON types ({bad}), no subscription halted on it: it was applied or passed over silently (list-titles {titles:?} -> {:?})",
                    total(cx, "cataloging/list-titles?pageSize=1").await
                ));
            }
            for h in &halted {
                if h.pointer("/event/id").and_then(Value::as_str) != Some(bad_id.as_str()) {
                    problems.push(format!("D7: a halt names another event than the malformed one ({bad_id}): {h}"));
                }
                if h.get("attempts").and_then(Value::as_u64) != Some(3) {
                    problems.push(format!("D7: {} halted on the malformed event with attempts {:?}, expected 3", sid(h), h.get("attempts")));
                }
            }
            if total(cx, "cataloging/list-titles?pageSize=1").await != titles {
                problems.push("D7: list-titles changed after the malformed event: a row was stored for it".into());
            }
            if total(cx, "circulation/search-catalog?pageSize=1").await != copies_n {
                problems.push("D7: search-catalog changed after the malformed event: the policy stock-first-copy acted on it".into());
            }
            info.push(format!("malformed event {bad_id} halted {:?}", halted.iter().map(sid).collect::<Vec<_>>()));
        }
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- wave 3 blueprint rows (nimbus steps 1, 2, 4)

/// The page and its total come from ONE read (blueprint `page`): while writes land between two
/// reads of the same query, the rows and the total must not disagree. A row that appears in the
/// items of one page read must be counted by the total of the very same read.
pub(super) async fn page_total(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let seed = 12;
    let first = fire_all(cx.api, (0..seed).map(|i| ("members/register-reader".to_string(), json!({ "name": format!("PT {tag} {i}"), "email": format!("pt.{tag}.{i}@example.org") }))).collect()).await;
    for s in first.iter().filter(|s| !s.ok()) {
        problems.push(format!("setup: POST {} answered {}: {}", s.path, s.status, s.raw));
    }
    if wait_total(cx, "members/list-readers?pageSize=1", |n| n >= seed as u64, Duration::from_secs(60)).await.is_none() {
        problems.push("harness: the seed readers did not reach list-readers".into());
        return Ok(verdict(problems, info));
    }
    // Writes that land while the reads run: every page read must be internally consistent.
    let writer = tokio::spawn({
        let api = cx.api.clone();
        let tag = tag.clone();
        async move {
            for i in 0..24 {
                let body = json!({ "name": format!("PT {tag} late {i}"), "email": format!("pt.{tag}.late.{i}@example.org") }).to_string();
                let _ = api.post("members/register-reader", &body, None).await;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }
    });
    let mut reads = 0;
    let start = Instant::now();
    while reads < 40 && start.elapsed() < Duration::from_secs(30) {
        let Some((status, body, raw)) = get_json(cx, "members/list-readers?pageSize=50", Duration::from_secs(10)).await else {
            problems.push("harness: list-readers did not answer".into());
            break;
        };
        if status != 200 {
            problems.push(format!("list-readers answered {status}: {raw}"));
            break;
        }
        let items = body.get("items").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
        let total = body.get("total").and_then(Value::as_u64).unwrap_or(0);
        if total < items as u64 || total < seed as u64 {
            problems.push(format!(
                "blueprint page: read {} listed {} items but total {} under concurrent writes (a total from a second read disagrees with the rows)",
                reads + 1, items, total
            ));
        }
        reads += 1;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    writer.await.ok();
    if let Some(final_total) = wait_total(cx, "members/list-readers?pageSize=1", |n| n >= seed as u64 + 24, Duration::from_secs(60)).await {
        let listed = all_rows(cx, "members/list-readers").await;
        if (listed.len() as u64) < final_total {
            problems.push(format!(
                "blueprint page: after settling, {} rows are listed but the total says {final_total}",
                listed.len()
            ));
        } else {
            info.push(format!("settled: {final_total} readers, {} rows listed, {reads} racing reads consistent", listed.len()));
        }
    } else {
        problems.push("the late writers never reached list-readers within 60 s".into());
    }
    Ok(verdict(problems, info))
}

/// Every command against the event store is bounded (blueprint STALL_MS): a store that accepts
/// and never answers fails the call within the stall bound plus margin, instead of hanging.
pub(super) async fn stall_bound(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let stores = Stores::detect(cx.st)?;
    let es = event_store(cx.st)?;
    let c = container(cx.st, &es.name)?;
    let since = now_stamp();
    // A paused store accepts nothing new but keeps its socket: every call stalls.
    docker(&["pause", &c])?;
    let tag = tag();
    let start = Instant::now();
    let sent = post(cx, "members/register-reader", json!({ "name": format!("SB {tag}"), "email": format!("sb.{tag}@example.org") })).await;
    let waited = start.elapsed();
    docker(&["unpause", &c])?;
    // 10 s stall bound (blueprint STALL_MS) plus harness margin.
    if waited > Duration::from_secs(25) {
        problems.push(format!(
            "blueprint stall: the command against a stalled store took {waited:.1?} (STALL_MS 10 s + margin exceeded)"
        ));
    } else {
        info.push(format!("command answered after {waited:.1?} against a paused store: {status} {raw}", status = sent.status, raw = sent.raw.chars().take(120).collect::<String>()));
    }
    // A read side must stay honest too: the list query answers from the read store.
    let start = Instant::now();
    let read = get_json(cx, "members/list-readers?pageSize=1", Duration::from_secs(15)).await;
    let took = start.elapsed();
    if read.is_none() || took > Duration::from_secs(15) {
        problems.push("the list query did not answer within 15 s while the event store was paused".into());
    }
    let _ = stores;
    let _ = since;
    Ok(verdict(problems, info))
}

/// /health lists at most 100 halted instances per manager, `ops status` every one (blueprint
/// HALTED_LIST_CAP). The instances are planted in the read store as nimbus-shaped halt documents,
/// which the coordinator answer 13:00 makes family-fixed.
pub(super) async fn halt_list_cap(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let Some((mongo, Kind::Mongo)) = stores.read.clone() else {
        return Ok(skip("the read store is not Mongo, so the nimbus-shaped halt documents cannot be planted here"));
    };
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    // 101 instances, ids ordered so a cap without a sort loses the wrong end.
    let docs: Vec<String> = (1..=101).map(|i| {
        format!(
            "{{ _id: 'hl.{tag}.{i:03}', state: {{}}, position: 0, retired: false, retiredAt: null, timers: {{}}, nextDue: null, outbox: [], halted: {{ error: 'planted {tag}', command: null, event: null, attempts: 3, since: new Date().toISOString() }}, parked: false }}"
        )
    }).collect();
    let script = format!(
        "const d=[{}]; db.getSiblingDB('app').createCollection('pm_loan_watch'); db.getSiblingDB('app').pm_loan_watch.insertMany(d.map(x=>{{return x}}))",
        docs.join(",")
    );
    stores.exec(&mongo, &["mongosh", "--quiet", "--eval", &script])?;
    // /health caps at 100, sorted by instance id.
    let Some((status, body, raw)) = get_json(cx, "health", Duration::from_secs(10)).await else {
        problems.push("harness: /health did not answer".into());
        return Ok(verdict(problems, info));
    };
    if status != 200 {
        problems.push(format!("/health answered {status}: {raw}"));
        return Ok(verdict(problems, info));
    }
    let halted = body.get("haltedProcesses").and_then(Value::as_array).cloned().unwrap_or_default();
    if halted.len() != 100 {
        problems.push(format!(
            "blueprint HALTED_LIST_CAP: /health lists {} halted instances, expected exactly the cap 100 (planted 101)",
            halted.len()
        ));
    } else {
        let first = halted[0].get("instance").and_then(Value::as_str).unwrap_or("");
        let last = halted[99].get("instance").and_then(Value::as_str).unwrap_or("");
        info.push(format!("/health lists 100 of 101, first {first:?} last {last:?}"));
    }
    // ops status lists every one and exits 1.
    let o = ops(cx, &["status"]);
    if o.missing {
        problems.push(format!("D5: the worker image has no `ops` repair CLI (`ops status`: {})", o.text));
    } else {
        if o.code != 1 {
            problems.push(format!("ops status exits {} with 101 halted instances, expected 1: {}", o.code, o.text));
        }
        let shown = o.json.as_ref().and_then(|j| j.get("haltedProcesses").and_then(Value::as_array))
            .map(|a| a.iter().filter(|e| e.get("instance").and_then(Value::as_str).is_some_and(|i| i.contains(&tag))).count())
            .unwrap_or(0);
        if shown != 101 {
            problems.push(format!("ops status shows {shown} of the 101 planted instances: {}", o.text));
        } else {
            info.push(format!("ops status shows all 101, exit {}", o.code));
        }
    }
    Ok(verdict(problems, info))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: i64) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(1_796_673_200_000 + ms).unwrap()
    }

    /// A worker killed at 10 s and dead 300 ms later.
    fn life(refused: &[i64], shown: u64, stored: u64) -> Life {
        Life { refused: refused.iter().map(|ms| at(*ms)).collect(), shown, stored, killed: at(10_000), dead: at(10_300) }
    }

    #[test]
    fn a_try_refused_after_the_death_of_its_worker_counts_for_nobody() {
        // Measured on python-esdb: the second refusal came 175 ms after the death of the worker that sent it.
        let first = Life { refused: vec![at(2_840), at(4_450)], shown: 1, stored: 1, killed: at(3_487), dead: at(4_275) };
        let second = Life { refused: vec![at(15_298)], shown: 2, stored: 2, killed: at(15_479), dead: at(16_271) };
        assert_eq!(crash_count_problems(&[first, second], 1, Some(3)), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_log_line_that_docker_hands_on_late_is_not_missed() {
        let (quiet, limit) = (Duration::from_millis(10), Duration::from_secs(5));
        let mut reads = 0;
        let late = all_refusals(1, at(20_000), (quiet, limit), || {
            reads += 1;
            Ok(if reads < 3 { vec![at(2_000)] } else { vec![at(2_000), at(21_000)] })
        });
        let all = late.await.unwrap();
        assert_eq!(by_worker(&all, &[at(0), at(10_000), at(20_000)]), [vec![at(2_000)], vec![], vec![at(21_000)]]);
        // A worker that halts too early is seen as that, not waited for without end.
        assert_eq!(all_refusals(1, at(20_000), (quiet, Duration::from_millis(50)), || Ok(vec![at(2_000)])).await.unwrap().len(), 1);
    }

    /// A log that shows the first `early` refusals in the first two reads and all of them from the third on.
    fn late_log(early: usize, all: &[i64]) -> impl FnMut() -> Result<Vec<DateTime<Utc>>> {
        let all: Vec<DateTime<Utc>> = all.iter().map(|ms| at(*ms)).collect();
        let mut reads = 0;
        move || {
            reads += 1;
            Ok(if reads < 3 { all[..early].to_vec() } else { all.clone() })
        }
    }

    const SHORT: (Duration, Duration) = (Duration::from_millis(10), Duration::from_millis(100));

    #[tokio::test]
    async fn a_late_log_line_of_the_third_failure_is_no_early_halt() {
        // The halt showed 80 ms after the third refusal, its line came later than that.
        let met = refusals_around_halt(at(9_080), SHORT, late_log(2, &[1_000, 5_000, 9_000])).await.unwrap();
        assert_eq!(halt_counting_problems(true, met, 2, Some(3)), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_late_log_line_of_the_third_failure_is_no_try_after_the_restart() {
        let (_, after) = refusals_around_halt(at(9_080), SHORT, late_log(2, &[1_000, 5_000, 9_000])).await.unwrap();
        assert_eq!(halt_durable_problems(after), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_forgiven_or_forgotten_count_fails_also_with_a_late_log() {
        // An outage counted as an attempt: halted after two real failures, also when a third comes after the halt.
        let met = refusals_around_halt(at(5_080), SHORT, late_log(1, &[1_000, 5_000])).await.unwrap();
        assert!(halt_counting_problems(true, met, 2, Some(3))[0].contains("halted after 2 real failures"));
        let met = refusals_around_halt(at(5_080), SHORT, late_log(2, &[1_000, 5_000, 9_000])).await.unwrap();
        assert!(halt_counting_problems(true, met, 2, Some(3))[0].contains("halted after 2 real failures"));
        // An outage that forgave the count: the halt needs a fourth failure, or never comes.
        let met = refusals_around_halt(at(13_080), SHORT, late_log(3, &[1_000, 5_000, 9_000, 13_000])).await.unwrap();
        assert!(halt_counting_problems(true, met, 2, Some(3))[0].contains("refused the row 4 times"));
        assert!(halt_counting_problems(false, (3, 0), 2, None)[0].contains("no halt"));
        assert!(halt_counting_problems(true, (3, 0), 2, Some(5))[0].contains("reads attempts 5"));
        // A restart that forgot the halt: the new worker tries the row again.
        let (_, after) = refusals_around_halt(at(9_080), SHORT, late_log(3, &[1_000, 5_000, 9_000, 30_000])).await.unwrap();
        assert!(halt_durable_problems(after)[0].contains("1 more times"));
    }

    #[test]
    fn a_refusal_right_before_the_kill_is_judged_by_the_stored_count() {
        assert!(crash_count_problems(&[life(&[8_300, 9_990], 1, 1), life(&[9_800], 2, 2)], 1, Some(3)).is_empty());
        assert!(crash_count_problems(&[life(&[8_300, 9_990], 1, 2), life(&[9_800], 3, 3)], 0, Some(3)).is_empty());
    }

    #[test]
    fn a_count_kept_in_memory_fails() {
        // Nothing is stored, each worker begins at 0: the last one needs three more.
        assert!(!crash_count_problems(&[life(&[9_000], 1, 0), life(&[6_000, 9_000], 2, 0)], 3, Some(3)).is_empty());
        // Stored on each failure, but a new worker begins at 0 again.
        assert!(!crash_count_problems(&[life(&[9_000], 1, 1), life(&[9_000], 1, 1)], 3, Some(3)).is_empty());
        assert!(!crash_count_problems(&[life(&[9_000], 1, 1), life(&[8_100, 9_700], 2, 2)], 3, Some(3)).is_empty());
    }

    #[test]
    fn a_worker_that_begins_at_0_again_fails_also_when_it_is_killed_after_its_halt() {
        // Two refusals count for the first worker, the second one forgets them and needs three of its own.
        assert!(!crash_count_problems(&[life(&[8_700, 10_200], 1, 2), life(&[6_500, 8_100, 9_700], 3, 3)], 0, Some(3)).is_empty());
    }

    #[test]
    fn a_count_lost_with_a_try_in_flight_fails() {
        assert!(!crash_count_problems(&[life(&[9_000, 11_000], 1, 0), life(&[9_000], 1, 1)], 2, Some(3)).is_empty());
        // The late refusal must not pay for a forgotten one.
        assert!(!crash_count_problems(&[life(&[9_000, 11_000], 1, 1), life(&[9_000], 2, 1)], 2, Some(3)).is_empty());
    }

    #[test]
    fn a_count_above_the_real_failures_fails() {
        assert!(!crash_count_problems(&[life(&[9_000, 11_000], 1, 2), life(&[9_000], 3, 3)], 0, Some(3)).is_empty());
        assert!(!crash_count_problems(&[life(&[9_000], 1, 1), life(&[9_000], 2, 2)], 0, Some(3)).is_empty());
        assert!(!crash_count_problems(&[life(&[9_000], 1, 1), life(&[9_000], 2, 2)], 1, Some(4)).is_empty());
    }

    #[test]
    fn swap_host_points_every_store_reference_elsewhere() {
        use super::swap_host;
        let to = "w3-no-such-store";
        assert_eq!(swap_host("http://esdb:3000", "esdb", to), "http://w3-no-such-store:3000");
        assert_eq!(swap_host("mongodb://u:p@mongo:27017/app?x=1", "mongo", to), "mongodb://u:p@w3-no-such-store:27017/app?x=1");
        assert_eq!(swap_host("postgres", "postgres", to), to);
        assert_eq!(swap_host("postgres:5432", "postgres", to), "w3-no-such-store:5432");
        assert_eq!(swap_host("postgresql://app:pw@postgres/app", "postgres", to), "postgresql://app:pw@w3-no-such-store/app");
        assert_eq!(swap_host("http://esdb", "esdb", to), "http://w3-no-such-store");
        assert_eq!(swap_host("http://esdbx:3000", "esdb", to), "http://esdbx:3000");
    }

    #[test]
    fn subscription_and_process_shapes() {
        use super::*;
        assert!(subscription_shape(&json!({"id": "titles_1", "state": "running"})).is_ok());
        assert!(subscription_shape(&json!({"id": "titles_1", "state": "retrying", "event": null})).is_err());
        assert!(subscription_shape(&json!({"id": "titles_1", "state": "retrying", "event": {"id": "4", "type": "read-after"}, "error": "e", "attempts": 0, "since": "2026-11-30T08:00:00.000Z"})).is_ok());
        let p = json!({"id": "pm_loan_watch_1", "instance": "i", "command": {"id": "c", "type": "t"}, "error": "e", "attempts": 3, "since": "2026-11-30T08:00:00.000Z"});
        assert!(halted_process_entry(&p).is_ok());
        let mut q = p.clone();
        q["command"] = Value::Null;
        assert!(halted_process_entry(&q).is_err());
        q["event"] = json!({"id": "9", "type": "x"});
        assert!(halted_process_entry(&q).is_ok());
        assert!(repair_shape("retry-instance", &json!({"retried": "pm_loan_watch_1", "instance": "i", "inbox": 1})).is_empty());
        assert!(!repair_shape("skip-instance", &json!({"skipped": "pm_loan_watch_1", "instance": "i"})).is_empty());
    }

    #[test]
    fn the_health_shape_wants_every_d10_key_and_entry_shape() {
        let good = json!({ "status": { "subscriptions": "OK", "processes": "HALTED", "worker": "OK" }, "haltedSubscriptions": [],
            "haltedProcesses": [{ "id": "pm_loan_watch_1", "instance": "l1", "command": {"id": "c1", "type": "check-out-copy"}, "error": "x", "attempts": 3, "since": "2026-11-30T08:00:00.000Z" }], "degraded": [] });
        assert!(d10_problems(&good).is_empty(), "{:?}", d10_problems(&good));
        let bad = json!({ "status": { "subscriptions": "OK", "worker": "OK" }, "haltedSubscriptions": [{ "id": "a" }], "haltedProcesses": [{ "id": "loan-watch" }] });
        let p = d10_problems(&bad);
        assert!(p.iter().any(|x| x.contains("status.processes")) && p.iter().any(|x| x.contains("degraded")) && p.len() == 4, "{p:?}");
    }

    #[test]
    fn the_key_shape_ignores_values_and_list_lengths() {
        assert_eq!(key_shape(&json!({ "a": [{ "b": 1 }, { "b": 2 }], "c": "x" })), key_shape(&json!({ "c": "y", "a": [{ "b": 9 }] })));
        assert_ne!(key_shape(&json!({ "a": 1 })), key_shape(&json!({ "b": 1 })));
    }

    #[test]
    fn subscription_ids_follow_1001_section_4() {
        let dir = std::env::temp_dir().join(format!("ct-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.esdm.yaml"), "kind: read-model\nname: titles\n---\nkind: policy\nname: stock-first-copy\n---\nkind: process-manager\nname: loan-watch\n---\nkind: event-handler\nname: send-loan-reminder\n---\nkind: event\nname: x\n").unwrap();
        let ids = expected_subscriptions(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(ids.into_iter().collect::<Vec<_>>(), ["handler_send_loan_reminder_1", "pm_loan_watch_1", "policy_stock_first_copy_1", "titles_1"]);
    }

    #[test]
    fn a_mangled_payload_changes_every_value_type() {
        let m = mangle(&json!({ "title": "x", "year": 2021, "ok": true, "tags": ["a"], "at": { "x": 1, "y": null } }));
        assert_eq!(m, json!({ "title": 12345, "year": "ct-not-a-number", "ok": "ct-not-a-boolean", "tags": 12345, "at": { "x": "ct-not-a-number", "y": 12345 } }));
    }

    #[test]
    fn the_token_is_found_in_both_command_forms() {
        assert_eq!(esdb_token("run --api-token=abc --http-enabled").as_deref(), Some("abc"));
        assert_eq!(esdb_token("run --api-token abc").as_deref(), Some("abc"));
        assert_eq!(esdb_token("run"), None);
    }
}
