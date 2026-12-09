//! Family contract tests: black-box checks of the runtime contract (proposal 1002) and the family rules
//! F1 to F9 on a running app. HTTP, Docker and the stores only, the same scenario on every target.

use super::*;
use chrono::{DateTime, Utc};

mod family;
pub use family::catalog;

pub const CHECKS: &[&str] = &[
    "health-shape",
    "role-split",
    "exactly-once",
    "halt-counting",
    "halt-health",
    "halt-event",
    "cursor-replay",
    "crash-count",
    "reaction-refusal",
    "pm-outbox",
    "self-restart",
    "store-restart",
    "search-recheck",
    "facets",
    "readiness",
    "feed-outage",
    "config-errors",
    "halt-durable",
    "pm-repair",
    "foreign-events",
    "page-total",
    "stall-bound",
    "halt-list-cap",
    "pm-timer-without-position",
    "pm-send-halts-instance-only",
    "feed-transport-cut",
    "pm-concurrent-steps",
];

pub struct Ctx<'a> {
    pub api: &'a Arc<Api>,
    pub st: &'a Stack,
    pub base: &'a str,
    pub app: &'a str,
    pub mock: Option<&'a mock::Shared>,
    pub boot_timeout: Duration,
    /// The app's canonical model, for the subscription ids 1001 section 4 derives from it.
    pub model: Option<std::path::PathBuf>,
}

/// (the rule a check holds, the bug class it catches).
pub fn describe(name: &str) -> (&'static str, &'static str) {
    match name {
        "exactly-once" => (
            "F1; 1002 sections 2, 7 and 9",
            "a policy or process-manager reaction that runs twice, or is lost, when the app is killed under load between the store write and the cursor move",
        ),
        "halt-counting" => (
            "F2; 1002 sections 1, 2 and 12; 1001 M16",
            "a transient failure that counts as an attempt (halt too early) or resets the count (never halts); a halt that a restart clears, or that `ops retry` does not resume at the event after a fix",
        ),
        "halt-health" => (
            "1002 sections 2, 3 and 12; F3; 1001 M16",
            "a halt that /health does not show, shows in the wrong shape or loses while other keys pass; one event one subscription cannot handle that halts or stops any other subscription; a halt a restart clears, or `ops retry` does not resume",
        ),
        "reaction-refusal" => (
            "D12; 1002 sections 6 and 8; F3",
            "a policy that halts, stops silently or retries (shows `retrying`) on a command its target refuses for a domain reason (unknown or malformed id: ILLEGAL_TRANSITION, final after one send)",
        ),
        "pm-outbox" => (
            "F4; D12; 0006 section 8; 1002 sections 3 and 6",
            "a process-manager command that overtakes a failing one, a refused command sent other than exactly 3 times (counted by the store on PostgreSQL), a halt /health does not show or that does not name the command with attempts 3",
        ),
        "self-restart" => ("F5", "a long-running service without a restart policy, or one that does not work again after its process died"),
        "store-restart" => (
            "F6; 1002 section 7",
            "events lost by a store restart, a replay, a subscription that no longer follows new events afterwards (its feed ended with the store, or its cursor is ahead) while /health reads OK",
        ),
        "search-recheck" => ("F8", "a search page that returns a row which no longer matches the filter, or a vanished row"),
        "facets" => ("F7; 0009 E4", "a facet that counts a value which is not a string"),
        "readiness" => ("R9-8; 1002", "/health/ready answering 200 before every server process listens or before a command can be served"),
        "health-shape" => ("D10; 1002 section 3; 1001 sections 2 (M16) and 4", "a /health without the D10 keys or entry shapes, missing store keys, subscription ids that do not follow the model"),
        "role-split" => ("D1; 1001 M16", "api and worker not one image in two roles, subscriptions running in the api, /health answered from memory instead of the store, a role that dies with the other"),
        "feed-outage" => ("D3; 1002 sections 1 and 10", "a feed that ends, halts or stays silent when the event store goes away, a read error not shown as retrying read-after, a worker that exits on it"),
        "config-errors" => ("D4; D3; 1002 section 11; 1001 M16", "a role that boots or exits other than 78 (a store host that does not resolve included), or retries for ever, on a wrong credential, a missing database or an unresolvable store; a credential error after boot that never halts"),
        "crash-count" => ("1002 section 12", "an attempt count kept in memory, or forgiven by a step that passes, so a crash loop never halts"),
        "cursor-replay" => ("1002 section 7; 1001 M7", "a cursor saved only on stop (or never), so a killed worker replays the whole history"),
        "halt-event" => ("1002 sections 2, 3 and 9; 1001 M16", "a subscription status that names the last failing event instead of the one it is stuck on, or reads OK, once a later key of the same projection recovers"),
        "halt-durable" => ("D5; 1002 sections 2, 12 and 13; 1001 M16", "a halt or its count lost by a restart, a missing or non-uniform repair CLI (`ops status`, `retry`, `skip`: output, exit codes and refusals), a cleared halt not resumed within 10 s"),
        "pm-repair" => ("D5; D10; F4; 1002 sections 3, 12 and 13; 1001 M16", "a halted process-manager instance cleared by a restart, events that arrived while halted passed over instead of replayed, `ops retry-instance` / `skip-instance` missing or wrong"),
        "foreign-events" => ("D7; 1002 section 15", "an event of an unhandled type that halts a subscription, a malformed event of a handled type applied or skipped silently"),
        "page-total" => (
            "blueprint page row; 1001 M13",
            "a list page whose total comes from a second read, so it disagrees with the rows listed while writes run",
        ),
        "stall-bound" => (
            "blueprint STALL_MS; 1002 section 10",
            "a command against an event store that accepts and never answers, which hangs instead of failing within the stall bound",
        ),
        "halt-list-cap" => (
            "blueprint HALTED_LIST_CAP; 1001 M11",
            "/health listing more than 100 halted process instances, or unsorted, and `ops status` not listing every one",
        ),
        "pm-timer-without-position" => (
            "blueprint R6-2f",
            "a due timer that never fires on an instance stored without a `position`, because the step's guard matches -1 exactly",
        ),
        "pm-send-halts-instance-only" => (
            "blueprint R6-6; error table (section 2)",
            "a failing process-manager command that halts or stops the whole subscription, is dropped or retried for ever instead of halting its instance after 3 sends",
        ),
        "feed-transport-cut" => (
            "blueprint R6-7; 1002 sections 1 and 16",
            "a feed connection that breaks on the request or in the middle of its answer and is counted as a failure, halts the subscription or loses events",
        ),
        "pm-concurrent-steps" => (
            "blueprint R6-1, R6-2 and R6-3",
            "two workers stepping one instance, where a stale write drops a queued command or sends one twice",
        ),
        _ => ("", ""),
    }
}

/// The checks that run on every app; the others need `library`.
const ANY_APP: &[&str] = &["facets", "readiness", "health-shape"];

/// The checks of the group `contract` on this app: an id of the catalog stands for the check that is its test.
pub fn group(app: &str) -> Vec<&'static str> {
    CHECKS.iter().copied().filter(|c| (app == "library" || ANY_APP.contains(c)) && !catalog::NAMED.iter().any(|n| n.0 == *c)).collect()
}

pub async fn run(name: &str, cx: &Ctx<'_>) -> Outcome {
    if cx.app != "library" && !ANY_APP.contains(&name) && name != "feed-transport-cut" {
        return skip("needs a policy, a process manager and a searched read model: run it with --app library");
    }
    let res = match name {
        "exactly-once" => exactly_once(cx).await,
        "halt-counting" => halt_counting(cx).await,
        "halt-health" => halt_health(cx).await,
        "reaction-refusal" => reaction_refusal(cx).await,
        "pm-outbox" => pm_outbox(cx).await,
        "self-restart" => self_restart(cx).await,
        "store-restart" => store_restart(cx).await,
        "search-recheck" => search_recheck(cx).await,
        "facets" => facets(cx).await,
        "readiness" => readiness(cx).await,
        "health-shape" => family::health_shape(cx).await,
        "role-split" => family::role_split(cx).await,
        "feed-outage" => family::feed_outage(cx).await,
        "config-errors" => family::config_errors(cx).await,
        "halt-event" => family::halt_event(cx).await,
        "cursor-replay" => family::cursor_replay(cx).await,
        "crash-count" => family::crash_count(cx).await,
        "halt-durable" => family::halt_durable(cx).await,
        "pm-repair" => family::pm_repair(cx).await,
        "foreign-events" => family::foreign_events(cx).await,
        "page-total" => family::page_total(cx).await,
        "stall-bound" => family::stall_bound(cx).await,
        "halt-list-cap" => family::halt_list_cap(cx).await,
        "pm-timer-without-position" => family::pm_timer_without_position(cx).await,
        "pm-send-halts-instance-only" => family::pm_send_halts_instance_only(cx).await,
        "feed-transport-cut" => family::feed_transport_cut(cx).await,
        "pm-concurrent-steps" => family::pm_concurrent_steps(cx).await,
        other => Err(anyhow!("unknown contract check {other}")),
    };
    res.unwrap_or_else(|e| verdict(vec![format!("harness: {e:#}")], vec![]))
}

// ---------------------------------------------------------------- docker and the stores

#[derive(Debug, Clone)]
struct Svc {
    name: String,
    image: String,
    /// One of the app's own services (api, worker), not a store.
    app: bool,
    command: String,
    env: BTreeMap<String, String>,
}

fn services(st: &Stack) -> Result<Vec<Svc>> {
    let doc: serde_yaml::Value = serde_yaml::from_slice(&std::fs::read(st.compose_dir.join("compose.bench.yaml"))?)?;
    let own = stack::app_services(&doc);
    let mut out = Vec::new();
    for (name, svc) in doc.get("services").and_then(|s| s.as_mapping()).into_iter().flatten() {
        let command = match svc.get("command") {
            Some(serde_yaml::Value::Sequence(l)) => l.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "),
            Some(serde_yaml::Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        let mut env = BTreeMap::new();
        match svc.get("environment") {
            Some(serde_yaml::Value::Mapping(m)) => {
                for (k, v) in m {
                    if let Some(k) = k.as_str() {
                        env.insert(k.to_string(), v.as_str().map(String::from).unwrap_or_else(|| serde_yaml::to_string(v).unwrap_or_default().trim().to_string()));
                    }
                }
            }
            Some(serde_yaml::Value::Sequence(l)) => {
                for (k, v) in l.iter().filter_map(|x| x.as_str()).filter_map(|x| x.split_once('=')) {
                    env.insert(k.to_string(), v.to_string());
                }
            }
            _ => {}
        }
        out.push(Svc {
            name: name.as_str().unwrap_or("").to_string(),
            image: svc.get("image").and_then(|i| i.as_str()).unwrap_or("").to_string(),
            app: name.as_str().is_some_and(|n| own.iter().any(|o| o == n)),
            command,
            env,
        });
    }
    Ok(out)
}

fn docker(args: &[&str]) -> Result<String> {
    let out = Command::new("docker").args(args).output().context("docker")?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() {
        bail!("docker {} failed: {}", args.join(" "), text.chars().take(300).collect::<String>());
    }
    Ok(text)
}

fn container(st: &Stack, svc: &str) -> Result<String> {
    let out = stack::compose(st, &["ps", "-a", "-q", svc], false)?;
    out.lines().map(str::trim).find(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_hexdigit())).map(String::from).ok_or_else(|| anyhow!("no container for service {svc}"))
}

fn inspect(c: &str, format: &str) -> String {
    docker(&["inspect", "-f", format, c]).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn logs_since(c: &str, since: &str) -> String {
    docker(&["logs", "--since", since, c]).unwrap_or_default()
}

fn tag() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:06x}", (fnv(&format!("{n}{}", std::process::id())) & 0xff_ffff))
}

const ERROR_WORDS: &[&str] = &["rror", "ERROR", "xception", "panic", "Traceback", "FATAL"];

/// What the app's own services logged about `needles` since `since`: the count and the last lines, as evidence.
fn app_log_about(st: &Stack, since: &str, needles: &[&str], last: usize) -> Vec<String> {
    let mut hits = Vec::new();
    for s in services(st).unwrap_or_default().iter().filter(|s| s.app) {
        let Ok(c) = container(st, &s.name) else { continue };
        hits.extend(logs_since(&c, since).lines().filter(|l| needles.iter().any(|n| l.contains(n))).map(|l| format!("{}: {}", s.name, brief(l, 400))));
    }
    let mut out = vec![format!("the app's own log has {} matching lines since then", hits.len())];
    out.extend(hits[hits.len().saturating_sub(last)..].iter().cloned());
    out
}

/// `docker kill` (SIGKILL) of every built service at once, as a crash of the whole app.
fn kill_app(st: &Stack) -> Result<Vec<String>> {
    let ids: Vec<String> = services(st)?.iter().filter(|s| s.app).filter_map(|s| container(st, &s.name).ok()).collect();
    let mut args = vec!["kill"];
    args.extend(ids.iter().map(String::as_str));
    let _ = docker(&args);
    Ok(ids)
}

fn start_containers(ids: &[String]) -> Result<()> {
    let mut args = vec!["start"];
    args.extend(ids.iter().map(String::as_str));
    docker(&args).map(|_| ())
}

/// Kills a container's main process from the host's pid namespace, so Docker sees a crash (a
/// `docker kill` counts as stopped by hand and the restart policy would not apply).
fn crash(c: &str, helper_image: &str) -> Result<()> {
    let pid = inspect(c, "{{.State.Pid}}");
    if pid.is_empty() || pid == "0" {
        bail!("container {c} is not running");
    }
    docker(&["run", "--rm", "--pid=host", "--network=none", "--user", "0:0", "--entrypoint", "sh", helper_image, "-c", &format!("kill -9 {pid}")]).map(|_| ())
}

async fn wait_container(c: &str, started_before: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        let state = inspect(c, "{{.State.Running}} {{.State.StartedAt}} {{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}");
        let mut p = state.split_whitespace();
        let (running, started, health) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
        if running == "true" && started != started_before && (health == "none" || health == "healthy") {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

fn states(st: &Stack) -> String {
    services(st)
        .unwrap_or_default()
        .iter()
        .map(|s| match container(st, &s.name) {
            Ok(c) => format!("{} {}", s.name, inspect(&c, "{{.State.Status}} restarts={{.RestartCount}}")),
            Err(_) => format!("{} (no container)", s.name),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A fresh stack: every check starts from empty stores, so one check never decides another.
async fn reset(cx: &Ctx<'_>) -> Result<()> {
    let _ = stack::down(cx.st, &[]);
    stack::track(cx.st);
    stack::compose(cx.st, &["up", "-d"], false)?;
    ready(cx, cx.boot_timeout).await
}

/// Ready, and three reads in a row answer: the client's pool holds no dead connection.
async fn ready(cx: &Ctx<'_>, timeout: Duration) -> Result<()> {
    stack::wait_ready(&cx.api.client, cx.base, timeout).await?;
    stack::wait_worker_alive(cx.st, timeout).await?;
    let start = Instant::now();
    let mut good = 0;
    while good < 3 && start.elapsed() < Duration::from_secs(30) {
        match cx.api.get("health").await {
            Ok(a) if a.status == 200 => good += 1,
            _ => {
                good = 0;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    Ok(())
}

async fn get_json(cx: &Ctx<'_>, path: &str, timeout: Duration) -> Option<(u16, Value, String)> {
    let r = cx.api.client.get(format!("{}/{}", cx.base, path)).timeout(timeout).send().await.ok()?;
    let status = r.status().as_u16();
    let raw = r.text().await.ok()?;
    Some((status, serde_json::from_str(&raw).unwrap_or(Value::Null), raw))
}

/// The halted entries of `/health/subscriptions`; None when the route does not answer.
async fn halted_subscriptions(cx: &Ctx<'_>) -> Option<Vec<Value>> {
    let (status, body, _) = get_json(cx, "health/subscriptions", Duration::from_secs(5)).await?;
    if status != 200 {
        return None;
    }
    Some(body.get("subscriptions")?.as_array()?.iter().filter(|s| s.get("state").and_then(Value::as_str) == Some("halted")).cloned().collect())
}

async fn total(cx: &Ctx<'_>, query: &str) -> Option<u64> {
    let a = cx.api.get(query).await.ok()?;
    if a.status != 200 {
        return None;
    }
    a.body.get("total").and_then(Value::as_u64)
}

async fn wait_total(cx: &Ctx<'_>, query: &str, want: impl Fn(u64) -> bool, timeout: Duration) -> Option<u64> {
    let start = Instant::now();
    let mut last = None;
    while start.elapsed() < timeout {
        last = total(cx, query).await;
        if last.is_some_and(&want) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    last.filter(|n| want(*n))
}

/// Every row of a list query, paged; empty when the query fails.
async fn all_rows(cx: &Ctx<'_>, query: &str) -> Vec<Value> {
    cx.api.scan(query, 50).await.map(|(rows, _)| rows).unwrap_or_default()
}

async fn wait_feed(feed: &Arc<Mutex<Feed>>, timeout: Duration, done: impl Fn(&Feed) -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if done(&feed.lock().unwrap()) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

struct Tap {
    feed: Arc<Mutex<Feed>>,
    stop: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

fn tap(cx: &Ctx<'_>) -> Tap {
    let feed = Arc::new(Mutex::new(Feed::default()));
    let stop = Arc::new(AtomicBool::new(false));
    // Four reads per usual interval: a burst after a restart stays inside one 50-row window.
    let task = spawn_feed_every(cx.api.clone(), feed.clone(), stop.clone(), Duration::from_millis(25));
    Tap { feed, stop, task }
}

impl Tap {
    async fn close(self) -> Arc<Mutex<Feed>> {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.task.await;
        self.feed
    }
}

// ---- store-side constraints: the black-box way to make one handler fail for real

struct Pg {
    svc: String,
    user: String,
    db: String,
}

fn pg_of(st: &Stack) -> Result<Option<Pg>> {
    Ok(services(st)?.into_iter().find(|s| s.image.starts_with("postgres")).map(|s| {
        let user = s.env.get("POSTGRES_USER").cloned().unwrap_or_else(|| "postgres".into());
        let db = s.env.get("POSTGRES_DB").cloned().unwrap_or_else(|| user.clone());
        Pg { svc: s.name, user, db }
    }))
}

fn psql(stores: &Stores, pg: &Pg, sql: &str) -> Result<String> {
    stores.exec(&pg.svc, &["psql", "-U", &pg.user, "-d", &pg.db, "-v", "ON_ERROR_STOP=1", "-At", "-c", sql])
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

/// A Mongo validator that refuses a document holding `token` as a value (top level or one level
/// down); `burn` makes the refusal take seconds, so a watcher can act between two attempts.
fn mongo_validator(token: &str, burn: u32) -> String {
    let values = r#"{ $reduce: { input: { $objectToArray: "$$ROOT" }, initialValue: [], in: { $concatArrays: ["$$value", { $cond: [{ $eq: [{ $type: "$$this.v" }, "object"] }, { $map: { input: { $objectToArray: "$$this.v" }, in: "$$this.v" } }, ["$$this.v"]] }] } } }"#;
    let refuse = if burn == 0 {
        "false".to_string()
    } else {
        format!(
            r#"{{ $lt: [{{ $reduce: {{ input: {{ $range: [0, {burn}] }}, initialValue: 0, in: {{ $add: ["$$value", {{ $reduce: {{ input: {{ $range: [0, 1500000] }}, initialValue: 0, in: {{ $add: ["$$value", 1] }} }} }}] }} }} }}, 0] }}"#
        )
    };
    format!(r#"{{ $expr: {{ $cond: [{{ $in: ["{token}", {values}] }}, {refuse}, true] }} }}"#)
}

/// A trigger body that refuses a row holding `token` (text or bytea hex) and matching `type_pattern`; it logs
/// before it raises a data exception, which is no lost race, no taken identity and no unreachable store.
fn pg_trigger_function(name: &str, token: &str, type_pattern: Option<&str>, sleep_s: u32) -> String {
    let also = type_pattern.map(|p| format!(" AND t ~* '{p}'")).unwrap_or_default();
    let sleep = if sleep_s > 0 { format!("PERFORM pg_sleep({sleep_s}); ") } else { String::new() };
    format!(
        "CREATE OR REPLACE FUNCTION {name}() RETURNS trigger AS $ct$ DECLARE t text := NEW::text; BEGIN \
         IF (position('{token}' in t) > 0 OR position('{}' in t) > 0){also} THEN {sleep}\
         RAISE LOG 'ct-poison-fail {token} % %', TG_TABLE_NAME, left(t, 300); \
         RAISE EXCEPTION 'ct-poison: row refused by the contract test' USING ERRCODE = '22P05'; END IF; \
         RETURN NEW; END $ct$ LANGUAGE plpgsql",
        hex(token)
    )
}

/// A constraint on the relations of one read model: a row holding the token is refused.
enum RowPoison {
    Mongo { svc: String, rels: Vec<String> },
    Pg { pg: Pg, rels: Vec<String> },
}

impl RowPoison {
    fn install(stores: &Stores, st: &Stack, read_model: &str, token: &str, slow: bool) -> Result<RowPoison> {
        let names = stores.relations()?;
        let rels: Vec<String> = matching(&names, read_model).into_iter().map(|r| r.0).collect();
        if rels.is_empty() {
            bail!("no collection or table for read model {read_model} among {}", names.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(", "));
        }
        match &stores.read {
            Some((svc, Kind::Mongo)) => {
                let v = mongo_validator(token, if slow { 4 } else { 0 });
                for rel in &rels {
                    let (db, coll) = rel.split_once('.').ok_or_else(|| anyhow!("odd relation {rel}"))?;
                    let js = format!(
                        "const d=db.getSiblingDB('{db}'); const r=d.runCommand({{collMod:'{coll}', validator:{v}, validationLevel:'strict', validationAction:'error'}}); d.adminCommand({{fsync:1}}); print(JSON.stringify({{ok:r.ok}}))"
                    );
                    let out = stores.exec(svc, &["mongosh", "--quiet", "--eval", &js])?;
                    if !out.contains("\"ok\":1") {
                        bail!("collMod on {rel} failed: {}", out.chars().take(300).collect::<String>());
                    }
                }
                Ok(RowPoison::Mongo { svc: svc.clone(), rels })
            }
            Some((_, Kind::Postgres { .. })) => {
                let pg = pg_of(st)?.ok_or_else(|| anyhow!("no postgres service"))?;
                psql(stores, &pg, &pg_trigger_function("ct_poison_row", token, None, if slow { 3 } else { 0 }))?;
                for rel in &rels {
                    let (schema, table) = rel.split_once('.').ok_or_else(|| anyhow!("odd relation {rel}"))?;
                    psql(stores, &pg, &format!("CREATE TRIGGER ct_poison_row BEFORE INSERT OR UPDATE ON \"{schema}\".\"{table}\" FOR EACH ROW EXECUTE FUNCTION ct_poison_row()"))?;
                }
                Ok(RowPoison::Pg { pg, rels })
            }
            None => bail!("no read store in the compose file"),
        }
    }

    fn remove(&self, stores: &Stores) -> Result<()> {
        match self {
            RowPoison::Mongo { svc, rels } => {
                for rel in rels {
                    let (db, coll) = rel.split_once('.').unwrap_or(("", rel));
                    stores.exec(svc, &["mongosh", "--quiet", "--eval", &format!("db.getSiblingDB('{db}').runCommand({{collMod:'{coll}', validator:{{}}, validationLevel:'off'}})")])?;
                }
            }
            RowPoison::Pg { pg, rels } => {
                for rel in rels {
                    let (schema, table) = rel.split_once('.').unwrap_or(("public", rel));
                    psql(stores, pg, &format!("DROP TRIGGER IF EXISTS ct_poison_row ON \"{schema}\".\"{table}\""))?;
                }
            }
        }
        Ok(())
    }

    /// Refuses rows holding `token` from now on instead of the token it was installed with.
    fn retarget(&self, stores: &Stores, token: &str, slow: bool) -> Result<()> {
        match self {
            RowPoison::Mongo { svc, rels } => {
                let v = mongo_validator(token, if slow { 4 } else { 0 });
                for rel in rels {
                    let (db, coll) = rel.split_once('.').unwrap_or(("", rel));
                    stores.exec(svc, &["mongosh", "--quiet", "--eval", &format!("db.getSiblingDB('{db}').runCommand({{collMod:'{coll}', validator:{v}, validationLevel:'strict', validationAction:'error'}})")])?;
                }
            }
            RowPoison::Pg { pg, .. } => {
                psql(stores, pg, &pg_trigger_function("ct_poison_row", token, None, if slow { 3 } else { 0 }))?;
            }
        }
        Ok(())
    }

    /// How often the store refused a row holding `needle` since `since` (the slow poison only on MongoDB).
    fn refused_rows(&self, container: &str, since: &str, needle: &str) -> usize {
        let log = logs_since(container, since);
        match self {
            RowPoison::Mongo { rels, .. } => count_mongo_row_refusals(&log, rels, needle),
            RowPoison::Pg { .. } => log.lines().filter(|l| l.contains(needle) && l.contains("ct-poison-fail")).count(),
        }
    }

    fn store_service(&self) -> &str {
        match self {
            RowPoison::Mongo { svc, .. } => svc,
            RowPoison::Pg { pg, .. } => &pg.svc,
        }
    }

    fn describe(&self) -> String {
        match self {
            RowPoison::Mongo { rels, .. } => format!("a validator on {}", rels.join(", ")),
            RowPoison::Pg { rels, .. } => format!("a trigger on {}", rels.join(", ")),
        }
    }

    /// How often the store refused the slow poison row since `since`, from the store's own log.
    fn refusals(&self, container: &str, since: &str) -> usize {
        self.refusals_in(&logs_since(container, since))
    }

    fn refusals_in(&self, log: &str) -> usize {
        match self {
            RowPoison::Mongo { rels, .. } => count_mongo_refusals(log, rels),
            RowPoison::Pg { .. } => log.lines().filter(|l| l.contains("ct-poison-fail")).count(),
        }
    }

    /// When the store refused the slow poison row since `since`. On a busy machine Docker gets a line late, so
    /// its time counts only where the line has none of its own.
    fn refusal_times(&self, container: &str, since: &str) -> Result<Vec<DateTime<Utc>>> {
        self.times_in(&docker(&["logs", "--timestamps", "--since", since, container])?)
    }

    fn times_in(&self, log: &str) -> Result<Vec<DateTime<Utc>>> {
        log.lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(_, line)| self.refusals_in(line) == 1)
            .map(|(docker_time, line)| {
                let own = serde_json::from_str::<Value>(line).ok().and_then(|v| v.pointer("/t/$date").and_then(Value::as_str).map(String::from));
                let at = own.as_deref().unwrap_or(docker_time);
                Ok(DateTime::parse_from_rfc3339(at).with_context(|| format!("no time in the log: {at}"))?.to_utc())
            })
            .collect()
    }

    /// Whether the store still works on a write to the poisoned relations, also one whose client is gone.
    fn busy(&self, stores: &Stores) -> Result<bool> {
        let out = match self {
            RowPoison::Mongo { svc, rels } => {
                let js = format!(
                    "print('open=' + db.getSiblingDB('admin').aggregate([{{$currentOp:{{allUsers:true}}}},{{$match:{{active:true, ns:{{$in:{}}}, op:{{$nin:['query','getmore']}}}}}}]).toArray().length)",
                    json!(rels)
                );
                stores.exec(svc, &["mongosh", "--quiet", "--eval", &js])?
            }
            RowPoison::Pg { pg, .. } => psql(stores, pg, "SELECT 'open=' || count(*) FROM pg_stat_activity WHERE wait_event = 'PgSleep'")?,
        };
        let n = out.split("open=").nth(1).and_then(|r| r.split_whitespace().next()).and_then(|n| n.parse::<u64>().ok());
        n.map(|n| n > 0).ok_or_else(|| anyhow!("the store did not say what it works on: {}", brief(&out, 300)))
    }

    /// Waits until the store has answered every write it holds: two looks in a row without one.
    async fn settled(&self, stores: &Stores) -> Result<()> {
        let start = Instant::now();
        let mut quiet = 0;
        while quiet < 2 {
            if start.elapsed() > Duration::from_secs(90) {
                bail!("the store still works on a poisoned write 90 s after its worker was killed");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            quiet = if self.busy(stores)? { 0 } else { quiet + 1 };
        }
        Ok(())
    }
}

/// Refusals of a row holding `needle`. An update's document shows only in its WRITE line, a document a
/// driver sends as an insert in the command body only in the COMMAND line: one op is counted once.
fn count_mongo_row_refusals(log: &str, rels: &[String], needle: &str) -> usize {
    let hits: Vec<&str> = log.lines().filter(|l| l.contains(needle)).collect();
    let commands = count_mongo_refusals(&hits.join("\n"), rels);
    let writes = hits
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("msg").and_then(Value::as_str) == Some("Slow query") && v.get("c").and_then(Value::as_str) == Some("WRITE"))
        .filter(|v| v.pointer("/attr/ns").and_then(Value::as_str).is_some_and(|ns| rels.iter().any(|r| r == ns)))
        .filter(|v| v.pointer("/attr/errCode").and_then(Value::as_u64) == Some(121))
        .count();
    commands.max(writes)
}

/// Slow write commands on the poisoned collections: only the burning validator makes one slow.
fn count_mongo_refusals(log: &str, rels: &[String]) -> usize {
    let colls: Vec<&str> = rels.iter().map(|r| r.split_once('.').map(|x| x.1).unwrap_or(r)).collect();
    log.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("msg").and_then(Value::as_str) == Some("Slow query") && v.get("c").and_then(Value::as_str) == Some("COMMAND"))
        .filter(|v| {
            let cmd = v.pointer("/attr/command");
            let slow = v.pointer("/attr/durationMillis").and_then(Value::as_u64).unwrap_or(0) >= 400;
            slow && ["insert", "update", "findAndModify", "findandmodify"].iter().any(|k| cmd.and_then(|c| c.get(*k)).and_then(Value::as_str).is_some_and(|c| colls.contains(&c)))
        })
        .count()
}

struct Esdb {
    base: String,
    token: String,
}

fn subject_parent(model: &Value) -> String {
    let subject = model.get("subject").and_then(Value::as_str).unwrap_or("/");
    subject.rsplit_once('/').map(|(p, _)| p).filter(|p| !p.is_empty()).unwrap_or("").to_string()
}

/// The store's newest event matching `event_label` (e.g. "listed"), with its envelope. Only an
/// event of this check (its slug starts with `ct-facet-`) is taken, whatever envelope depth the
/// generator puts the payload at (`data` or `data.payload`).
async fn store_event_of(cx: &Ctx<'_>, e: &Esdb, tag: &str, event_label: &str) -> Result<Option<Value>> {
    let r = cx.api.client.post(format!("{}/api/v1/read-events", e.base)).bearer_auth(&e.token).header("content-type", "application/json").body(json!({ "subject": "/", "options": { "recursive": true } }).to_string()).send().await?;
    let text = r.text().await?;
    let needle = format!("ct-facet-{tag}");
    let slug_of = |p: &Value| p.pointer("/data/slug").or_else(|| p.pointer("/data/payload/slug")).and_then(Value::as_str).map(String::from);
    let found = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v.get("payload").cloned())
        .rfind(|p| {
            let is_match = p.get("type").and_then(Value::as_str).is_some_and(|t| label_is(&label(t), event_label));
            let is_ours = slug_of(p).is_some_and(|s| s.starts_with(&needle));
            is_match && is_ours
        });
    Ok(found)
}

/// One raw event into EventSourcingDB, behind the app's back.
async fn esdb_write_raw(cx: &Ctx<'_>, e: &Esdb, event: Value) -> Result<std::result::Result<String, String>> {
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

fn esdb_of(st: &Stack) -> Result<Option<Esdb>> {
    let Some(svc) = services(st)?.into_iter().find(|s| s.image.contains("eventsourcingdb")) else { return Ok(None) };
    let token = svc
        .command
        .split_whitespace()
        .find_map(|a| a.strip_prefix("--api-token=").map(String::from))
        .or_else(|| {
            let mut it = svc.command.split_whitespace();
            while let Some(a) = it.next() {
                if a == "--api-token" {
                    return it.next().map(String::from);
                }
            }
            None
        })
        .ok_or_else(|| anyhow!("no --api-token in the command of service {}", svc.name))?;
    let c = container(st, &svc.name)?;
    let ip = inspect(&c, "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}");
    let ip = ip.split_whitespace().next().ok_or_else(|| anyhow!("service {} has no address", svc.name))?.to_string();
    Ok(Some(Esdb { base: format!("http://{ip}:3000"), token }))
}

/// A JSON schema without recursion (the store refuses a self-reference) that forbids `token`
/// as a value down to `depth` levels.
fn schema_without(token: &str, depth: usize) -> Value {
    let mut clean = json!({ "not": { "const": token } });
    for _ in 0..depth {
        clean = json!({ "allOf": [
            { "not": { "const": token } },
            { "if": { "type": "object" }, "then": { "additionalProperties": clean.clone() } },
            { "if": { "type": "array" }, "then": { "items": clean.clone() } }
        ] });
    }
    json!({ "type": "object", "properties": {}, "additionalProperties": clean })
}

/// A constraint on the event store: an event of one type that holds the token cannot be appended.
enum EventPoison {
    Esdb { event_type: String },
    Pg { pg: Pg },
}

impl EventPoison {
    async fn install(cx: &Ctx<'_>, stores: &Stores, event_label: &str, token: &str) -> Result<EventPoison> {
        if let Some(e) = esdb_of(cx.st)? {
            let r = cx.api.client.post(format!("{}/api/v1/read-event-types", e.base)).bearer_auth(&e.token).send().await?;
            let text = r.text().await?;
            let types: Vec<String> = text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter_map(|v| v.pointer("/payload/eventType").and_then(Value::as_str).map(String::from))
                .collect();
            let event_type = types
                .iter()
                .find(|t| label_is(&label(t), event_label))
                .cloned()
                .ok_or_else(|| anyhow!("the event store knows no event type like {event_label}: {}", types.join(", ")))?;
            let body = json!({ "eventType": event_type, "schema": schema_without(token, 4) });
            let r = cx.api.client.post(format!("{}/api/v1/register-event-schema", e.base)).bearer_auth(&e.token).header("content-type", "application/json").body(body.to_string()).send().await?;
            let status = r.status().as_u16();
            if status != 200 {
                bail!("register-event-schema for {event_type} answered {status}: {}", r.text().await.unwrap_or_default().chars().take(200).collect::<String>());
            }
            return Ok(EventPoison::Esdb { event_type });
        }
        let pg = pg_of(cx.st)?.ok_or_else(|| anyhow!("no EventSourcingDB and no Postgres service: where are the events?"))?;
        let pattern = event_label.replace('-', "[-_. ]?");
        psql(stores, &pg, &pg_trigger_function("ct_poison_event", token, Some(&pattern), 0))?;
        psql(
            stores,
            &pg,
            "DO $ct$ DECLARE r record; BEGIN FOR r IN SELECT schemaname, tablename FROM pg_tables WHERE schemaname NOT IN ('pg_catalog','information_schema') LOOP \
             EXECUTE format('CREATE TRIGGER ct_poison_event BEFORE INSERT OR UPDATE ON %I.%I FOR EACH ROW EXECUTE FUNCTION ct_poison_event()', r.schemaname, r.tablename); END LOOP; END $ct$",
        )?;
        Ok(EventPoison::Pg { pg })
    }

    /// Lifts the constraint; false where the store cannot (EventSourcingDB keeps a registered schema for good).
    fn remove(&self, stores: &Stores) -> Result<bool> {
        match self {
            EventPoison::Esdb { .. } => Ok(false),
            EventPoison::Pg { pg } => {
                psql(
                    stores,
                    pg,
                    "DO $ct$ DECLARE r record; BEGIN FOR r IN SELECT schemaname, tablename FROM pg_tables WHERE schemaname NOT IN ('pg_catalog','information_schema') LOOP \
                     EXECUTE format('DROP TRIGGER IF EXISTS ct_poison_event ON %I.%I', r.schemaname, r.tablename); END LOOP; END $ct$",
                )?;
                Ok(true)
            }
        }
    }

    fn describe(&self) -> String {
        match self {
            EventPoison::Esdb { event_type } => format!("an event schema on {event_type} in EventSourcingDB"),
            EventPoison::Pg { .. } => "a trigger on every table of the Postgres event store".into(),
        }
    }

    /// The refusals the store logged since `since` (table per refusal); None where it keeps no log of them.
    fn refusals(&self, cx: &Ctx<'_>, since: &str) -> Option<Vec<String>> {
        match self {
            EventPoison::Esdb { .. } => None,
            EventPoison::Pg { pg } => {
                let c = container(cx.st, &pg.svc).ok()?;
                Some(logs_since(&c, since).lines().filter_map(|l| l.split("ct-poison-fail ").nth(1)).map(|x| x.split_whitespace().nth(1).unwrap_or("?").to_string()).collect())
            }
        }
    }
}

// ---------------------------------------------------------------- the library scenario

fn title_body(tag: &str, k: usize) -> Value {
    let c = copy_row(600_000 + k);
    json!({ "title": format!("Vertrag {tag} Band {k}"), "authors": c["authors"], "isbn": format!("978-3-{}-{k:05}-0", &tag[..2.min(tag.len())]), "genre": c["genre"], "year": 2021,
        "subjects": c["subjects"], "branch": c["branch"], "lat": c["lat"], "lng": c["lng"], "inventoryNumber": format!("CT-{tag}-T{k}"), "shelfMark": c["shelfMark"] })
}

fn copy_body(tag: &str, k: usize) -> Value {
    let mut c = copy_row(500_000 + k);
    c["inventoryNumber"] = json!(format!("CT-{tag}-C{k}"));
    c["title"] = json!(format!("Ausleihe {tag} Nummer {k}"));
    c
}

/// A check-out whose reminder and due date have passed: the process manager acts at once.
fn overdue_checkout(copy: &str, reader: &str, mail: &str) -> Value {
    json!({ "id": copy, "readerId": reader, "email": mail, "dueAt": "2026-01-08T17:00:00Z", "remindAt": "2026-01-05T08:00:00Z" })
}

async fn post(cx: &Ctx<'_>, path: &str, body: Value) -> Sent {
    fire(cx.api, path, &body).await
}

/// Like `post`, but sent again while the app answers nothing or 5xx: for probes after a restart.
async fn post_until_up(cx: &Ctx<'_>, path: &str, body: Value, timeout: Duration) -> Sent {
    let start = Instant::now();
    loop {
        let s = post(cx, path, body.clone()).await;
        if !s.broken() || start.elapsed() >= timeout {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// `n` readers with a card (active, so a fee can block them); their ids.
async fn active_readers(cx: &Ctx<'_>, tag: &str, n: usize, problems: &mut Vec<String>) -> Vec<String> {
    let readers = fire_all(cx.api, (0..n).map(|i| ("members/register-reader".to_string(), json!({ "name": format!("Leser {tag} {i}"), "email": format!("ct.{tag}.{i}@example.org") }))).collect()).await;
    let ids: Vec<String> = readers.iter().filter_map(|s| s.id.clone()).collect();
    for s in readers.iter().filter(|s| !s.ok()) {
        problems.push(format!("setup: POST {} answered {}: {}", s.path, s.status, s.raw));
    }
    let cards = fire_all(cx.api, ids.iter().enumerate().map(|(i, id)| ("members/issue-card".to_string(), json!({ "id": id, "cardNumber": format!("CT-{tag}-{i:03}"), "validUntil": "2030-12-31" }))).collect()).await;
    for s in cards.iter().filter(|s| !s.ok()) {
        problems.push(format!("setup: POST {} answered {}: {}", s.path, s.status, s.raw));
    }
    ids
}

async fn copies(cx: &Ctx<'_>, tag: &str, n: usize, problems: &mut Vec<String>) -> Vec<String> {
    let sent = fire_all(cx.api, (0..n).map(|k| ("circulation/add-copy".to_string(), copy_body(tag, k))).collect()).await;
    for s in sent.iter().filter(|s| !s.ok()) {
        problems.push(format!("setup: POST {} answered {}: {}", s.path, s.status, s.raw));
    }
    sent.iter().filter_map(|s| s.id.clone()).collect()
}

/// What the log holds for one overdue loan: [loan-opened, borrower-reminded, loan-overdue, fine-charged, reader-blocked].
fn chain(f: &Feed, copy: &str, reader: &str) -> ([usize; 5], Vec<String>) {
    let loans: Vec<String> = f.log.iter().filter(|e| label_is(&e.label, "loan-opened") && has_string(&e.payload, copy)).map(|e| e.agg_id.clone()).collect();
    let n = |want: &str, pred: &dyn Fn(&Ev) -> bool| f.log.iter().filter(|e| label_is(&e.label, want) && pred(e)).count();
    let counts = [
        loans.len(),
        n("borrower-reminded", &|e| loans.contains(&e.agg_id)),
        n("loan-overdue", &|e| loans.contains(&e.agg_id)),
        n("fine-charged", &|e| loans.iter().any(|l| has_string(&e.payload, l))),
        n("reader-blocked", &|e| e.agg_id == reader),
    ];
    (counts, loans)
}

const CHAIN: [&str; 5] = ["loan-opened", "borrower-reminded", "loan-overdue", "fine-charged", "reader-blocked"];

fn feed_problems(f: &Feed, problems: &mut Vec<String>) {
    for x in f.vanished.iter().take(3) {
        problems.push(format!("event window: {x}"));
    }
    for x in f.overflow.iter().take(3) {
        problems.push(format!("the event window overflowed (more than 45 new events between two reads: a replay?), counts may be incomplete: {x}"));
    }
}

// ---------------------------------------------------------------- F1: exactly-once reactions

const EO_KILLS: usize = 8;
/// Check-outs a round may send; every round has its own copies.
const EO_LOANS: usize = 120;
const EO_TITLES: usize = 300;
const EO_READERS: usize = 40;
/// Milliseconds of load before each kill: different lengths, so the kills meet different backlogs.
const EO_KILL_AFTER: [u64; EO_KILLS] = [1200, 1500, 1800, 2100, 900, 2400, 1300, 2000];

#[derive(Debug, Default, Clone, PartialEq)]
struct Totals {
    titles: Option<u64>,
    copies: Option<u64>,
    on_loan: Option<u64>,
    loans: Option<u64>,
    overdue: Option<u64>,
    fines: Option<u64>,
    blocked: Option<u64>,
}

async fn totals(cx: &Ctx<'_>) -> Totals {
    Totals {
        titles: total(cx, "cataloging/list-titles?pageSize=1").await,
        copies: total(cx, "circulation/search-catalog?pageSize=1").await,
        on_loan: total(cx, "circulation/search-catalog?status=on-loan&pageSize=1").await,
        loans: total(cx, "circulation/list-loans?pageSize=1").await,
        overdue: total(cx, "circulation/list-loans?statuses=overdue&pageSize=1").await,
        fines: total(cx, "fines/list-fines?pageSize=1").await,
        blocked: total(cx, "members/list-readers?status=blocked&pageSize=1").await,
    }
}

/// Values of `field` that more than one row of the list carries, with their count.
async fn repeated(cx: &Ctx<'_>, query: &str, field: &str) -> Vec<(String, usize)> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for row in all_rows(cx, query).await {
        if let Some(v) = row.get(field).and_then(Value::as_str) {
            *seen.entry(v.to_string()).or_insert(0) += 1;
        }
    }
    let mut out: Vec<(String, usize)> = seen.into_iter().filter(|(_, n)| *n > 1).collect();
    out.sort();
    out
}

/// Kills the whole app eight times under load, so each kill meets reactions between their store write and
/// their cursor move. Afterwards each title has one first copy, each check-out one loan, each loan one fee.
// blueprint-test: R5-1.kills-under-load-lose-and-repeat-nothing
async fn exactly_once(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let readers = Arc::new(active_readers(cx, &tag, EO_READERS, &mut problems).await);
    let pool = EO_KILLS * EO_LOANS;
    let copy_ids = Arc::new(copies(cx, &tag, pool, &mut problems).await);
    if readers.len() < EO_READERS || copy_ids.len() < pool {
        problems.push(format!("setup refused: {} of {EO_READERS} readers, {} of {pool} copies", readers.len(), copy_ids.len()));
        return Ok(verdict(problems, info));
    }
    if wait_total(cx, "circulation/search-catalog?pageSize=1", |n| n == pool as u64, Duration::from_secs(240)).await.is_none() {
        problems.push(format!("setup: search-catalog holds {:?} of {pool} copies after 240 s", total(cx, "circulation/search-catalog?pageSize=1").await));
        return Ok(verdict(problems, info));
    }
    let next_title = Arc::new(AtomicUsize::new(0));
    let broken: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut sent = (0usize, 0usize);
    for (round, after) in EO_KILL_AFTER.iter().enumerate() {
        let stop = Arc::new(AtomicBool::new(false));
        let round_titles = Arc::new(AtomicUsize::new(0));
        let next_loan = Arc::new(AtomicUsize::new(0));
        let mut writers = Vec::new();
        for _ in 0..4 {
            let (api, stop, next_title, round_titles, tag) = (cx.api.clone(), stop.clone(), next_title.clone(), round_titles.clone(), tag.clone());
            writers.push(tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) && round_titles.fetch_add(1, Ordering::Relaxed) < EO_TITLES {
                    let k = next_title.fetch_add(1, Ordering::Relaxed);
                    fire(&api, "cataloging/catalog-title", &title_body(&tag, k)).await;
                    tokio::time::sleep(Duration::from_millis(12)).await;
                }
            }));
        }
        for _ in 0..2 {
            let (api, stop, next_loan, copy_ids, readers, tag) = (cx.api.clone(), stop.clone(), next_loan.clone(), copy_ids.clone(), readers.clone(), tag.clone());
            writers.push(tokio::spawn(async move {
                loop {
                    let k = next_loan.fetch_add(1, Ordering::Relaxed);
                    if stop.load(Ordering::Relaxed) || k >= EO_LOANS {
                        break;
                    }
                    let i = round * EO_LOANS + k;
                    fire(&api, "circulation/check-out-copy", &overdue_checkout(&copy_ids[i], &readers[i % readers.len()], &format!("ct.{tag}.loan{i}@example.org"))).await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }));
        }
        tokio::time::sleep(Duration::from_millis(*after)).await;
        let ids = kill_app(cx.st)?;
        stop.store(true, Ordering::Relaxed);
        for w in writers {
            let _ = w.await;
        }
        sent.0 += round_titles.load(Ordering::Relaxed).min(EO_TITLES);
        sent.1 += next_loan.load(Ordering::Relaxed).min(EO_LOANS);
        tokio::time::sleep(Duration::from_millis(300)).await;
        start_containers(&ids)?;
        if let Err(e) = ready(cx, Duration::from_secs(180)).await {
            broken.lock().unwrap().push(format!("kill {round}: the app did not come back: {e} ({})", states(cx.st)));
            break;
        }
    }
    problems.extend(broken.lock().unwrap().drain(..));
    // The answer of a command that was in flight at a kill is unknown, so nothing is compared
    // with what was sent: the read side's own totals must agree with each other.
    let agree = |t: &Totals| {
        t.titles.is_some() && t.copies == t.titles.map(|n| n + pool as u64) && t.loans.is_some() && t.loans == t.on_loan && t.overdue == t.loans && t.fines == t.loans
    };
    let start = Instant::now();
    let mut last = totals(cx).await;
    let mut same_since = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let now = totals(cx).await;
        if now != last {
            same_since = Instant::now();
            last = now;
        }
        let quiet = same_since.elapsed();
        if (agree(&last) && quiet >= Duration::from_secs(9)) || quiet >= Duration::from_secs(60) || start.elapsed() >= Duration::from_secs(420) {
            break;
        }
    }
    info.push(format!(
        "{EO_KILLS} kills under load (about {} titles and {} overdue check-outs sent); read side {:.0} s after the last kill: {last:?}",
        sent.0,
        sent.1,
        start.elapsed().as_secs_f64()
    ));
    let (titles, copies_now, on_loan, loans, overdue, fines) =
        (last.titles.unwrap_or(0), last.copies.unwrap_or(0), last.on_loan.unwrap_or(0), last.loans.unwrap_or(0), last.overdue.unwrap_or(0), last.fines.unwrap_or(0));
    if copies_now > titles + pool as u64 {
        let twice = repeated(cx, "circulation/search-catalog", "titleId").await;
        problems.push(format!(
            "F1 doubled: {titles} titles have {} first copies: the policy stock-first-copy minted a second copy after a kill for {} titles, e.g. titleId {:?}",
            copies_now - pool as u64,
            twice.len(),
            twice.iter().take(3).collect::<Vec<_>>()
        ));
    } else if copies_now < titles + pool as u64 {
        problems.push(format!(
            "1002 section 2 lost: {titles} titles have only {} first copies: the policy stock-first-copy skipped {} title-cataloged events after a kill",
            copies_now.saturating_sub(pool as u64),
            titles + pool as u64 - copies_now
        ));
    }
    if loans > on_loan {
        let twice = repeated(cx, "circulation/list-loans", "copyId").await;
        problems.push(format!(
            "F1 doubled: {on_loan} copies are on loan and {loans} loans exist: the policy open-loan-on-check-out opened a second loan after a kill, e.g. copyId {:?}",
            twice.iter().take(3).collect::<Vec<_>>()
        ));
    } else if loans < on_loan {
        problems.push(format!("1002 section 2 lost: {on_loan} copies are on loan and only {loans} loans exist: the policy open-loan-on-check-out skipped {} check-outs after a kill", on_loan - loans));
    }
    if overdue < loans {
        problems.push(format!(
            "1002 section 2 lost: {loans} loans with passed dates, only {overdue} turned overdue: the process manager dropped a reminder or an overdue step after a kill (statuses: {:?} on-loan, {:?} reminded)",
            total(cx, "circulation/list-loans?statuses=on-loan&pageSize=1").await,
            total(cx, "circulation/list-loans?statuses=reminded&pageSize=1").await
        ));
    }
    if fines > overdue {
        let twice = repeated(cx, "fines/list-fines", "loanId").await;
        problems.push(format!(
            "F1 doubled: {overdue} overdue loans and {fines} fines: the process manager charged a fee twice after a kill, e.g. loanId {:?}",
            twice.iter().take(3).collect::<Vec<_>>()
        ));
    } else if fines < overdue {
        problems.push(format!("1002 section 2 lost: {overdue} overdue loans and only {fines} fines: the process manager dropped charge-fine after a kill for {} loans", overdue - fines));
    }
    // Every reader with a fee is blocked (once: the state machine refuses a second block anyway).
    let fined: HashSet<String> = all_rows(cx, "fines/list-fines").await.iter().filter_map(|r| r.get("readerId").and_then(Value::as_str).map(String::from)).collect();
    if let Some(blocked) = wait_total(cx, "members/list-readers?status=blocked&pageSize=1", |n| n == fined.len() as u64, Duration::from_secs(60)).await.or(last.blocked) {
        if blocked != fined.len() as u64 {
            problems.push(format!("1002 section 2 lost: {} readers have a fee, {blocked} are blocked: the policy block-on-fee skipped a fine-charged event after a kill", fined.len()));
        }
    }
    let h = halted_subscriptions(cx).await.unwrap_or_default();
    if !h.is_empty() {
        problems.push(format!("after the kills a subscription is halted: {}", Value::Array(h)));
    }
    if titles < 200 || loans < 100 {
        problems.push(format!("harness: too little load reached the app ({titles} titles, {loans} loans), the kills proved nothing"));
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- F2: halt counting

/// One projection fails for real three times, with the store gone in between. The store's own
/// log counts the real failures; the halt must come with the third, not earlier and not later.
async fn halt_counting(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let token = format!("ct-slow-{}", tag());
    let poison = RowPoison::install(&stores, cx.st, "readers", &token, true)?;
    info.push(format!("{} refuses the reader named {token}, taking seconds per refusal", poison.describe()));
    let store = container(cx.st, poison.store_service())?;
    let ok = post(cx, "members/register-reader", json!({ "name": "Vor dem Gift", "email": format!("ct.before.{}@example.org", tag()) })).await;
    if !ok.ok() || wait_total(cx, "members/list-readers?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push(format!("harness: with the constraint in place a normal reader does not reach the read side (POST answered {}: {})", ok.status, ok.raw));
        return Ok(verdict(problems, info));
    }
    let since = now_stamp();
    let sent = post(cx, "members/register-reader", json!({ "name": token, "email": format!("{token}.b@example.org") })).await;
    if !sent.ok() {
        problems.push(format!("the poison command was not accepted (POST answered {}: {}): the read model seems to be written in the command's own transaction, so no subscription can fail on it", sent.status, sent.raw));
        return Ok(verdict(problems, info));
    }
    let mut outages = 0;
    let mut halt_seen: Option<DateTime<Utc>> = None;
    // What /health/subscriptions said about the stuck event, each change once, with the real failures so far.
    let mut seen: Vec<String> = Vec::new();
    let began = Instant::now();
    'attempts: for k in 1..=3usize {
        let start = Instant::now();
        let outage_due;
        loop {
            let real = poison.refusals(&store, &since);
            if let Some((200, body, _)) = get_json(cx, "health/subscriptions", Duration::from_secs(5)).await {
                for e in body.get("subscriptions").and_then(Value::as_array).into_iter().flatten().filter(|e| e.get("state").and_then(Value::as_str) != Some("running")) {
                    let line = format!(
                        "{} attempts {} ({})",
                        e.get("state").and_then(Value::as_str).unwrap_or("?"),
                        e.get("attempts").cloned().unwrap_or(Value::Null),
                        brief(e.get("error").and_then(Value::as_str).unwrap_or(""), 70)
                    );
                    if seen.last().is_none_or(|l| !l.ends_with(&line)) && seen.len() < 14 {
                        seen.push(format!("{:.0} s, {real} real: {line}", began.elapsed().as_secs_f64()));
                    }
                    if halt_seen.is_none() && e.get("state").and_then(Value::as_str) == Some("halted") {
                        halt_seen = Some(Utc::now());
                    }
                }
            }
            // The log can lag behind the halt: the failures before it are counted at the end.
            if halt_seen.is_some() {
                break 'attempts;
            }
            if real >= k {
                outage_due = k < 3 && real == k;
                break;
            }
            if start.elapsed() >= Duration::from_secs(150) {
                problems.push(format!("only {real} real failures within 150 s (waiting for number {k}): the subscription no longer tries ({})", states(cx.st)));
                break 'attempts;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if outage_due {
            // The store goes away before the next attempt can fail for real: it meets a dead store.
            docker(&["kill", &store])?;
            tokio::time::sleep(Duration::from_secs(8)).await;
            let before = inspect(&store, "{{.State.StartedAt}}");
            docker(&["start", &store])?;
            if !wait_container(&store, &before, Duration::from_secs(90)).await {
                problems.push(format!("harness: the store did not come back after the outage ({})", states(cx.st)));
                break;
            }
            outages += 1;
        }
    }
    info.push(format!("{outages} store outages of 8 s between the real failures"));
    if !seen.is_empty() {
        info.push(format!("/health/subscriptions over time: {}", seen.join(" | ")));
    }
    if problems.is_empty() {
        // The halt must show now, and no fourth real attempt may follow.
        let start = Instant::now();
        let mut entry: Option<Value> = None;
        while start.elapsed() < Duration::from_secs(60) && entry.is_none() {
            entry = halted_subscriptions(cx).await.and_then(|h| h.first().cloned());
            if entry.is_none() {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        if entry.is_some() && halt_seen.is_none() {
            halt_seen = Some(Utc::now());
        }
        let met = family::refusals_around_halt(halt_seen.unwrap_or(DateTime::<Utc>::MAX_UTC), family::HALT_WATCHED, || poison.refusal_times(&store, &since)).await?;
        info.push(format!("real failures in the store's log: {} until the halt showed, {} after it", met.0, met.1));
        let now = halted_subscriptions(cx).await.unwrap_or_default();
        let shown = now.first().or(entry.as_ref());
        problems.extend(family::halt_counting_problems(halt_seen.is_some(), met, outages, shown.and_then(|e| e.get("attempts")).and_then(Value::as_u64)));
        if now.len() > 1 {
            problems.push(format!("more than one subscription halted: {}", Value::Array(now.clone())));
        }
        if let Some(e) = shown {
            info.push(format!("halted entry: {e}"));
            if let Err(x) = subscription_shape(e) {
                problems.push(format!("1002 section 3: the halted entry has the wrong shape ({x}): {e}"));
            }
        }
        if halt_seen.is_some() && now.is_empty() {
            problems.push("the halt was shown and then vanished from /health/subscriptions without a restart".into());
        }
    }
    info.push(format!("services: {}", states(cx.st)));
    // The fix and a restart keep the halt; `ops retry` resumes at the event it stopped on.
    poison.remove(&stores)?;
    let ids = kill_app(cx.st)?;
    start_containers(&ids)?;
    if let Err(e) = ready(cx, Duration::from_secs(180)).await {
        problems.push(format!("after the fix and a restart the app did not come back: {e}"));
        return Ok(verdict(problems, info));
    }
    let shown = family::retry_after_fix(cx, "members/list-readers", "name", &token, &mut problems, &mut info).await;
    let after = halted_subscriptions(cx).await.unwrap_or_default();
    if shown && !after.is_empty() {
        problems.push(format!("after the fix and `ops retry` /health/subscriptions still lists a halt: {}", Value::Array(after)));
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- rule 3: the halt in /health

async fn halt_health(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let token = format!("ct-poison-{tag}");
    let poison = RowPoison::install(&stores, cx.st, "titles", &token, false)?;
    info.push(format!("{} refuses the title {token}", poison.describe()));
    let before = post(cx, "cataloging/catalog-title", title_body(&tag, 0)).await;
    if !before.ok() || wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push(format!("harness: with the constraint in place a normal title does not reach the read side (POST answered {}: {})", before.status, before.raw));
        return Ok(verdict(problems, info));
    }
    let mut body = title_body(&tag, 1);
    body["title"] = json!(token);
    let sent = post(cx, "cataloging/catalog-title", body).await;
    if !sent.ok() {
        problems.push(format!("the poison command was not accepted (POST answered {}: {}): the read model seems to be written in the command's own transaction, so no subscription can fail on it", sent.status, sent.raw));
        return Ok(verdict(problems, info));
    }
    // Three attempts with backoff: the halt has to show within two capped pauses.
    let start = Instant::now();
    let mut halted = Vec::new();
    while start.elapsed() < Duration::from_secs(90) {
        halted = halted_subscriptions(cx).await.unwrap_or_default();
        if !halted.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if halted.is_empty() {
        let subs = get_json(cx, "health/subscriptions", Duration::from_secs(5)).await.map(|x| brief(&x.2, 600)).unwrap_or_default();
        problems.push(format!("1002 section 2: 90 s after an event its projection cannot store, no subscription is halted in /health/subscriptions: {subs}"));
    } else {
        info.push(format!("halted {:.1} s after the poison event: {}", start.elapsed().as_secs_f64(), halted[0]));
    }
    // The halt stays visible while other keys and other subscriptions go on.
    let mut later = Vec::new();
    let mut lost_at = None;
    for i in 0..12usize {
        let s = post(cx, "cataloging/catalog-title", title_body(&tag, 10 + i)).await;
        if s.ok() {
            later.push(i);
        } else {
            problems.push(format!("while halted: POST catalog-title answered {}: {}", s.status, s.raw));
        }
        let r = post(cx, "members/register-reader", json!({ "name": format!("Leser {tag} {i}"), "email": format!("ct.{tag}.{i}@example.org") })).await;
        if !r.ok() {
            problems.push(format!("while halted: POST register-reader answered {}: {}", r.status, r.raw));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !halted.is_empty() && lost_at.is_none() {
            match get_json(cx, "health", Duration::from_secs(5)).await {
                Some((200, body, raw)) => {
                    let listed = body.get("haltedSubscriptions").and_then(Value::as_array).cloned().unwrap_or_default();
                    let status = body.pointer("/status/subscriptions").and_then(Value::as_str).unwrap_or("");
                    if listed.is_empty() || status != "HALTED" {
                        lost_at = Some(format!("{i} s and {} other keys later /health reads status.subscriptions {status:?} with {} halted entries: {}", i + 1, listed.len(), brief(&raw, 300)));
                    }
                }
                Some((status, _, raw)) => lost_at = Some(format!("/health answered {status} while a subscription is halted (it must stay 200): {}", brief(&raw, 200))),
                None => lost_at = Some("/health did not answer while a subscription is halted".into()),
            }
        }
    }
    if let Some(x) = lost_at {
        problems.push(format!("1002 section 3: the halt did not stay visible: {x}"));
    }
    if !halted.is_empty() {
        let now = halted_subscriptions(cx).await.unwrap_or_default();
        if now.len() != 1 {
            problems.push(format!("expected exactly one halted subscription (the titles projection), /health/subscriptions lists {}: {}", now.len(), Value::Array(now.clone())));
        }
        for e in &now {
            if let Err(x) = subscription_shape(e) {
                problems.push(format!("1002 section 3: halted entry in the wrong shape ({x}): {e}"));
            }
            if e.get("attempts").and_then(Value::as_u64) != Some(3) {
                problems.push(format!("1002 section 2: the halted entry reads attempts {:?}, expected 3: {e}", e.get("attempts")));
            }
            let ty = e.pointer("/event/type").and_then(Value::as_str).unwrap_or("");
            if !label_is(&label(ty), "title-cataloged") {
                problems.push(format!("the halted entry names event type {ty:?}, expected the title-cataloged event it stopped on: {e}"));
            }
        }
        if let Some((_, body, _)) = get_json(cx, "health", Duration::from_secs(5)).await {
            let listed = body.get("haltedSubscriptions").and_then(Value::as_array).cloned().unwrap_or_default();
            for e in &listed {
                if let Err(x) = subscription_shape(e) {
                    problems.push(format!("1002 section 3: /health haltedSubscriptions entry in the wrong shape ({x}): {e}"));
                }
            }
            let ids = |v: &[Value]| v.iter().filter_map(|e| e.get("id").and_then(Value::as_str).map(String::from)).collect::<Vec<_>>();
            if ids(&listed) != ids(&now) {
                problems.push(format!("/health haltedSubscriptions names {:?}, /health/subscriptions halts {:?}", ids(&listed), ids(&now)));
            }
        }
    }
    // Every other subscription still works: a loan runs through policies, process manager, projections and the mailer.
    for x in probe(cx, &tag, 50, false).await {
        problems.push(format!("1002 section 2: with only the titles projection halted, {x}"));
    }
    // And the policy on the poisoned event type itself: every title's first copy.
    let want_copies = (later.len() + 3) as u64;
    let got = wait_total(cx, "circulation/search-catalog?pageSize=1", |n| n >= want_copies, Duration::from_secs(60)).await;
    if got.is_none() {
        problems.push(format!(
            "1002 section 2: the halt of one projection stopped another subscription: search-catalog holds {:?} first copies, expected {want_copies} (one per title, the poisoned one included, and the probe's copy)",
            total(cx, "circulation/search-catalog?pageSize=1").await
        ));
    }
    if wait_total(cx, "members/list-readers?pageSize=1", |n| n >= 13, Duration::from_secs(60)).await.is_none() {
        problems.push(format!("1002 section 2: the halt of one projection stopped another: list-readers holds {:?} of 13 readers", total(cx, "members/list-readers?pageSize=1").await));
    }
    let titles = all_rows(cx, "cataloging/list-titles").await;
    if titles.iter().any(|r| r.get("title").and_then(Value::as_str) == Some(token.as_str())) {
        problems.push("harness: the poisoned title is in list-titles, the constraint did not hold".into());
    }
    info.push(format!("{} of {} later titles show in list-titles while halted (either is allowed)", titles.len().saturating_sub(1), later.len()));
    // The fix and a restart keep the halt; `ops retry` resumes at the event, nothing skipped.
    poison.remove(&stores)?;
    let ids = kill_app(cx.st)?;
    start_containers(&ids)?;
    if let Err(e) = ready(cx, Duration::from_secs(180)).await {
        problems.push(format!("after the fix and a restart the app did not come back: {e}"));
        return Ok(verdict(problems, info));
    }
    family::retry_after_fix(cx, "cataloging/list-titles", "title", &token, &mut problems, &mut info).await;
    let want = (later.len() + 2) as u64;
    if wait_total(cx, "cataloging/list-titles?pageSize=1", |n| n == want, Duration::from_secs(30)).await.is_none() {
        problems.push(format!(
            "1002 section 2: after the fix and `ops retry` list-titles holds {} of {want} titles (an event was skipped, or the subscription stayed halted)",
            all_rows(cx, "cataloging/list-titles").await.len()
        ));
    } else {
        let after = halted_subscriptions(cx).await.unwrap_or_default();
        if !after.is_empty() {
            problems.push(format!("after the fix and `ops retry` /health/subscriptions still lists a halt: {}", Value::Array(after)));
        }
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- rules 6 and 8: a refusal is final

/// A fee for a reader id that is unknown, malformed or oversized: the policy's block-reader is
/// refused, which ends the reaction. The policy must neither halt nor stop.
async fn reaction_refusal(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let t = tap(cx);
    let readers = active_readers(cx, &tag, 1, &mut problems).await;
    let Some(reader) = readers.first().cloned() else {
        t.close().await;
        return Ok(verdict(problems, info));
    };
    settle(&t.feed, Duration::from_secs(30), |f| f.log.len() >= 2).await;
    let long = "x".repeat(600);
    let odd: Vec<(&str, String)> = vec![("unknown", format!("ct-unknown-{tag}")), ("malformed", MALFORMED_ID.to_string()), ("600 characters", long)];
    let mut accepted = 0u64;
    for (what, id) in &odd {
        let s = post(cx, "fines/charge-fine", json!({ "readerId": id, "loanId": format!("ct-loan-{tag}-{what}"), "amount": 200 })).await;
        if s.broken() {
            problems.push(format!("charge-fine for an {what} reader id answered {}: {}", s.status, s.raw));
        } else if s.ok() {
            accepted += 1;
        } else {
            info.push(format!("charge-fine refuses an {what} reader id at the door ({})", s.status));
        }
    }
    // D12: a domain refusal is final after one send, so no subscription may show `retrying` or attempts for it.
    let start = Instant::now();
    let mut retried: Vec<String> = Vec::new();
    while start.elapsed() < Duration::from_secs(10) {
        if let Some((_, body, _)) = get_json(cx, "health/subscriptions", Duration::from_secs(5)).await {
            for e in body.get("subscriptions").and_then(Value::as_array).into_iter().flatten() {
                let st = e.get("state").and_then(Value::as_str).unwrap_or("");
                if st != "running" && !retried.iter().any(|r| r.starts_with(e.get("id").and_then(Value::as_str).unwrap_or("?"))) {
                    retried.push(format!("{}: {}", e.get("id").and_then(Value::as_str).unwrap_or("?"), brief(&e.to_string(), 300)));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    for r in &retried {
        problems.push(format!("D12; 1002 sections 6 and 8: a policy command refused for a domain reason (ILLEGAL_TRANSITION on an unknown or malformed subject) was not final after one send: {r}"));
    }
    let s = post(cx, "fines/charge-fine", json!({ "readerId": reader, "loanId": format!("ct-loan-{tag}-real"), "amount": 200 })).await;
    if !s.ok() {
        problems.push(format!("charge-fine for a real reader answered {}: {}", s.status, s.raw));
    }
    let r2 = reader.clone();
    let blocked = wait_feed(&t.feed, Duration::from_secs(90), move |f| f.count("reader-blocked", |e| e.agg_id == r2) >= 1).await;
    let halted = halted_subscriptions(cx).await.unwrap_or_default();
    if !halted.is_empty() {
        problems.push(format!(
            "1002 sections 6 and 8: a command the target refused halted a subscription (a refusal is final, not a failure): {}",
            Value::Array(halted.clone())
        ));
    }
    if !blocked {
        let subs = get_json(cx, "health/subscriptions", Duration::from_secs(5)).await.map(|x| brief(&x.2, 500)).unwrap_or_default();
        problems.push(format!(
            "after {accepted} fees for odd reader ids the policy block-on-fee no longer reacts: a real reader's fee did not block the reader within 90 s{}. /health/subscriptions: {subs}",
            if halted.is_empty() { " and no halt is shown (F3: a throw while handling must count as an attempt and end in a visible halt)" } else { "" }
        ));
    }
    if wait_total(cx, "fines/list-fines?pageSize=1", |n| n == accepted + 1, Duration::from_secs(60)).await.is_none() {
        problems.push(format!("list-fines holds {:?} fines, expected {} (the fines projection stopped on an odd reader id)", total(cx, "fines/list-fines?pageSize=1").await, accepted + 1));
    }
    let feed = t.close().await;
    let f = feed.lock().unwrap();
    let n = f.count("reader-blocked", |e| e.agg_id == reader);
    if n > 1 {
        problems.push(format!("the real reader was blocked {n} times"));
    }
    info.push(format!("{accepted} of {} odd reader ids accepted by charge-fine; the real reader was blocked: {blocked}", odd.len()));
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- F4: the process manager's outbox

async fn pm_outbox(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let t = tap(cx);
    let readers = active_readers(cx, &tag, 2, &mut problems).await;
    let copy_ids = copies(cx, &tag, 3, &mut problems).await;
    if readers.len() < 2 || copy_ids.len() < 3 {
        t.close().await;
        return Ok(verdict(problems, info));
    }
    settle(&t.feed, Duration::from_secs(30), |f| f.log.len() >= 7).await;
    // A first loan runs the whole chain: the baseline, and the store then knows every event type.
    let s = post(cx, "circulation/check-out-copy", overdue_checkout(&copy_ids[0], &readers[0], &format!("ct.{tag}.0@example.org"))).await;
    if !s.ok() {
        problems.push(format!("check-out answered {}: {}", s.status, s.raw));
    }
    let (c0, r0) = (copy_ids[0].clone(), readers[0].clone());
    let began = Instant::now();
    if !wait_feed(&t.feed, Duration::from_secs(120), move |f| chain(f, &c0, &r0).0.iter().all(|n| *n >= 1)).await {
        let got = chain(&t.feed.lock().unwrap(), &copy_ids[0], &readers[0]).0;
        problems.push(format!("the baseline loan did not run its chain within 120 s: {got:?} of {CHAIN:?}"));
        t.close().await;
        return Ok(verdict(problems, info));
    }
    let chain_s = began.elapsed().as_secs_f64();
    // The poisoned loan: its reader id is the token, and the store refuses that reader's fine.
    let token = format!("ct-pm-{tag}");
    let poison = match EventPoison::install(cx, &stores, "fine-charged", &token).await {
        Ok(p) => p,
        Err(e) => {
            t.close().await;
            return Ok(skip(&format!("no store-side way to refuse one event here: {e:#}")));
        }
    };
    info.push(format!("{} refuses the fine of reader {token}; a normal loan ran its chain in {chain_s:.1} s", poison.describe()));
    let since = now_stamp();
    let s = post(cx, "circulation/check-out-copy", overdue_checkout(&copy_ids[1], &token, &format!("ct.{tag}.poison@example.org"))).await;
    if !s.ok() {
        problems.push(format!("the poisoned check-out answered {}: {}", s.status, s.raw));
    }
    let c1 = copy_ids[1].clone();
    let tk = token.clone();
    let overdue = wait_feed(&t.feed, Duration::from_secs(120), move |f| chain(f, &c1, &tk).0[2] >= 1).await;
    let loan = {
        let f = t.feed.lock().unwrap();
        chain(&f, &copy_ids[1], &token).1.first().cloned()
    };
    let Some(loan) = loan.filter(|_| overdue) else {
        problems.push("the poisoned loan never turned overdue within 120 s, so its fine was never due".into());
        t.close().await;
        return Ok(verdict(problems, info));
    };
    // The return queues a second command (shelve-copy) behind the fine that cannot be charged.
    let ret = post(cx, "circulation/return-loan", json!({ "id": loan, "returnedOn": "2026-01-10" })).await;
    if !ret.ok() {
        problems.push(format!("return-loan on the overdue loan answered {}: {}", ret.status, ret.raw));
    }
    let start = Instant::now();
    let mut shown: Option<(f64, String)> = None;
    let mut shelved = false;
    while start.elapsed() < Duration::from_secs(120) {
        if shown.is_none() {
            for path in ["health", "health/subscriptions"] {
                if let Some((_, _, raw)) = get_json(cx, path, Duration::from_secs(5)).await {
                    if raw.contains(&loan) {
                        shown = Some((start.elapsed().as_secs_f64(), format!("/{path}: {}", brief(&raw, 500))));
                        break;
                    }
                }
            }
        }
        shelved = t.feed.lock().unwrap().count("copy-shelved", |e| e.agg_id == copy_ids[1]) > 0;
        if shelved || shown.as_ref().is_some_and(|(at, _)| start.elapsed().as_secs_f64() - at >= 20.0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if shelved {
        problems.push("F4 order: the copy was shelved while the fine before it in the same instance's outbox still fails: a later command overtook the failing one".into());
    }
    if shown.is_some() {
        let entry = get_json(cx, "health", Duration::from_secs(5)).await.and_then(|(_, b, _)| {
            b.get("haltedProcesses").and_then(Value::as_array).and_then(|l| l.iter().find(|e| e.to_string().contains(&loan)).cloned())
        });
        match entry {
            Some(e) => {
                if e.get("attempts").and_then(Value::as_u64) != Some(3) {
                    problems.push(format!("D12: the command the store refuses was not tried exactly 3 times before the halt (attempts {:?}): {e}", e.get("attempts")));
                }
                let ty = e.pointer("/command/type").and_then(Value::as_str).unwrap_or("");
                if e.pointer("/command/id").and_then(Value::as_str).is_none_or(str::is_empty) || !label_is(&label(ty), "charge-fine") {
                    problems.push(format!("D12; 1002 section 3: the halted instance does not name the refused command {{id, type: charge-fine}}: {e}"));
                }
            }
            None => problems.push(format!("1002 section 3: /health haltedProcesses has no entry for the instance of loan {loan}")),
        }
    }
    match &shown {
        Some((at, where_)) => info.push(format!("the halted instance (loan {loan}) showed {at:.1} s after the return in {where_}")),
        None => {
            let h = get_json(cx, "health", Duration::from_secs(5)).await.map(|x| brief(&x.2, 500)).unwrap_or_default();
            problems.push(format!("F4: 120 s after its command began to fail, neither /health nor /health/subscriptions names the instance (loan {loan}): {h}"));
            info.extend(app_log_about(cx.st, &since, &[loan.as_str(), token.as_str()], 3));
        }
    }
    if t.feed.lock().unwrap().count("fine-charged", |e| has_string(&e.payload, &loan)) > 0 {
        problems.push("harness: the fine was charged, the store-side constraint did not hold".into());
    }
    if let Some(r) = poison.refusals(cx, &since) {
        let elsewhere: Vec<&String> = r.iter().filter(|t| t.as_str() == "?").collect();
        info.push(format!("the store refused the fine {} times (tables: {})", r.len(), r.iter().cloned().collect::<HashSet<_>>().into_iter().collect::<Vec<_>>().join(", ")));
        if r.len() > 3 || (shown.is_some() && r.len() != 3) {
            problems.push(format!("F4; D12: the store refused the fine {} times, expected exactly 3 sends of the refused command and none after the halt", r.len()));
        }
        let _ = elsewhere;
    } else {
        info.push("EventSourcingDB keeps no log of refused appends: the number of strikes is not counted on this store".into());
        info.push("EventSourcingDB answers the refused append with 409 \"schema conflict\", the status of a failed precondition (\"state conflict\"): only the text tells it from a lost race".into());
    }
    // Another instance still works: the halt is one instance's, not the feed's.
    let s = post(cx, "circulation/check-out-copy", overdue_checkout(&copy_ids[2], &readers[1], &format!("ct.{tag}.1@example.org"))).await;
    if !s.ok() {
        problems.push(format!("check-out after the halt answered {}: {}", s.status, s.raw));
    }
    let (c2, r2) = (copy_ids[2].clone(), readers[1].clone());
    if !wait_feed(&t.feed, Duration::from_secs(120), move |f| chain(f, &c2, &r2).0.iter().all(|n| *n >= 1)).await {
        let f = t.feed.lock().unwrap();
        problems.push(format!(
            "0006 section 8: with one instance failing, another loan no longer runs its chain within 120 s: {:?} of {CHAIN:?} (the halt is one instance's, not the feed's)",
            chain(&f, &copy_ids[2], &readers[1]).0
        ));
    }
    let feed = t.close().await;
    let f = feed.lock().unwrap();
    if f.count("copy-shelved", |e| e.agg_id == copy_ids[1]) > 0 && !shelved {
        problems.push("F4 order: the copy was shelved later, although the fine before it never went out".into());
    }
    feed_problems(&f, &mut problems);
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- F5 and F6: restarts

/// One round through every subscription: a title and its first copy, an overdue loan up to the blocked
/// reader and the mail, and its payment. Returns what did not arrive, naming the silent subscription.
async fn probe(cx: &Ctx<'_>, tag: &str, n: usize, with_title: bool) -> Vec<String> {
    let mut p = Vec::new();
    let word = format!("ctprobe{tag}x{n}");
    let wait = Duration::from_secs(90);
    if with_title {
        let mut title = title_body(tag, 900 + n);
        title["title"] = json!(format!("Probe {word}"));
        title["isbn"] = json!(format!("978-3-99-{n:05}-{}", &tag[..1]));
        let s = post_until_up(cx, "cataloging/catalog-title", title, wait).await;
        if !s.ok() {
            p.push(format!("POST catalog-title answered {}: {}", s.status, s.raw));
        } else {
            if wait_total(cx, &format!("cataloging/get-title-by-isbn?isbn=978-3-99-{n:05}-{}", &tag[..1]), |n| n >= 1, wait).await.is_none() {
                p.push("a new title never showed in get-title-by-isbn (the titles projection is silent)".into());
            }
            if wait_total(cx, &format!("circulation/search-catalog?q={word}&pageSize=1"), |n| n >= 1, wait).await.is_none() {
                p.push("a new title's first copy never showed in search-catalog (the policy stock-first-copy or the catalog projection is silent)".into());
            }
        }
    }
    let mail = format!("{word}@example.org");
    let r = post_until_up(cx, "members/register-reader", json!({ "name": format!("Probe {word}"), "email": mail }), wait).await;
    let c = post_until_up(cx, "circulation/add-copy", copy_body(tag, 900 + n), wait).await;
    let (Some(reader), Some(copy)) = (r.id.clone(), c.id.clone()) else {
        p.push(format!("POST register-reader answered {}, add-copy {}", r.status, c.status));
        return p;
    };
    let card = format!("CT-{word}");
    let s = post_until_up(cx, "members/issue-card", json!({ "id": reader, "cardNumber": card, "validUntil": "2030-12-31" }), wait).await;
    let s2 = post_until_up(cx, "circulation/check-out-copy", overdue_checkout(&copy, &reader, &mail), wait).await;
    if !s.ok() || !s2.ok() {
        p.push(format!("POST issue-card answered {}, check-out-copy {}: {}", s.status, s2.status, s2.raw));
        return p;
    }
    let reader_status = |want: &'static str| {
        let card = card.clone();
        async move {
            let start = Instant::now();
            let mut status = String::new();
            while start.elapsed() < wait {
                status = cx.api.get(&format!("members/get-reader-by-card?cardNumber={card}")).await.ok().and_then(|a| items(&a.body).first().and_then(|r| r.get("status").and_then(Value::as_str).map(String::from))).unwrap_or_default();
                if status == want {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            Err(status)
        }
    };
    let blocked = reader_status("blocked").await;
    // Where the chain stopped says which subscription is silent.
    // Each projection runs on its own, so the loan and the fine may show after the block.
    let start = Instant::now();
    let (loans, fines, loan_status) = loop {
        let loans = all_rows(cx, &format!("circulation/list-loans?copyId={copy}")).await;
        let fines = all_rows(cx, &format!("fines/list-fines?readerId={reader}")).await;
        let loan_status = loans.first().and_then(|l| l.get("status").and_then(Value::as_str)).unwrap_or("").to_string();
        if blocked.is_err() || (loan_status == "overdue" && !fines.is_empty()) || start.elapsed() > wait {
            break (loans, fines, loan_status);
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    };
    if let Err(status) = blocked {
        p.push(format!(
            "an overdue loan did not block its reader within 90 s: {} loans for the copy (status {loan_status:?}), {} fines for the reader, reader status {status:?}. Silent: {}",
            loans.len(),
            fines.len(),
            if loans.is_empty() {
                "the policy open-loan-on-check-out or the loans projection"
            } else if loan_status != "overdue" {
                "the process manager loan-watch (or the loans projection)"
            } else if fines.is_empty() {
                "the process manager's charge-fine or the fines projection"
            } else {
                "the policy block-on-fee or the readers projection"
            }
        ));
        return p;
    }
    if loans.len() != 1 || loan_status != "overdue" {
        p.push(format!("the reader is blocked, but list-loans shows {} loans for the copy with status {loan_status:?} (the loans projection is silent)", loans.len()));
    }
    if let Some(m) = cx.mock {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) && !m.lock().unwrap().hits.contains_key(&mail) {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        if !m.lock().unwrap().hits.contains_key(&mail) {
            p.push("the reminder mail never reached the mailer within 30 s of the block (the outbound handler send-loan-reminder is silent)".into());
        }
    }
    match fines.first().and_then(|f| f.get("id").and_then(Value::as_str)) {
        None => p.push("the reader is blocked, but list-fines shows no fine (the fines projection is silent)".into()),
        Some(fine) => {
            let s = post_until_up(cx, "fines/pay-fine", json!({ "id": fine, "paidOn": "2026-01-12" }), wait).await;
            if !s.ok() {
                p.push(format!("POST pay-fine answered {}: {}", s.status, s.raw));
            } else if let Err(status) = reader_status("active").await {
                p.push(format!("a paid fine did not lift the block within 90 s, reader status {status:?} (the policy unblock-on-payment is silent)"));
            }
        }
    }
    p
}

async fn self_restart(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let svcs = services(cx.st)?;
    let helper = svcs.iter().find(|s| !s.app && !s.image.is_empty()).map(|s| s.image.clone()).ok_or_else(|| anyhow!("no store image to send the signal from"))?;
    for s in &svcs {
        let policy = container(cx.st, &s.name).map(|c| inspect(&c, "{{.HostConfig.RestartPolicy.Name}}")).unwrap_or_default();
        if policy != "unless-stopped" && policy != "always" {
            problems.push(format!("F5: service {} has restart policy {policy:?}, expected unless-stopped", s.name));
        }
    }
    for x in probe(cx, &tag, 0, true).await {
        problems.push(format!("before any crash: {x}"));
    }
    // The app's own services first, then the stores.
    let order: Vec<&Svc> = svcs.iter().filter(|s| s.app).chain(svcs.iter().filter(|s| !s.app)).collect();
    for (i, s) in order.iter().enumerate() {
        let c = container(cx.st, &s.name)?;
        let before = inspect(&c, "{{.State.StartedAt}}");
        let since = now_stamp();
        if let Err(e) = crash(&c, &helper) {
            problems.push(format!("harness: could not crash {}: {e:#}", s.name));
            continue;
        }
        let t0 = Instant::now();
        if wait_container(&c, &before, Duration::from_secs(60)).await {
            info.push(format!("{} came back {:.1} s after its process was killed", s.name, t0.elapsed().as_secs_f64()));
        } else {
            problems.push(format!("F5: {} did not come back within 60 s after its process was killed ({})", s.name, inspect(&c, "{{.State.Status}} exit={{.State.ExitCode}}")));
            let _ = docker(&["start", &c]);
            wait_container(&c, &before, Duration::from_secs(60)).await;
        }
        if let Err(e) = ready(cx, Duration::from_secs(180)).await {
            problems.push(format!("after the crash of {} the api is not ready: {e} ({})", s.name, states(cx.st)));
            continue;
        }
        let silent = probe(cx, &tag, i + 1, true).await;
        if !silent.is_empty() {
            let h = get_json(cx, "health", Duration::from_secs(5)).await.map(|x| brief(&x.2, 300)).unwrap_or_default();
            for x in silent {
                problems.push(format!("after the crash of {} ({}): {x}. /health meanwhile: {h}", s.name, if s.app { "the app's own service" } else { s.image.as_str() }));
            }
            info.extend(app_log_about(cx.st, &since, ERROR_WORDS, 3).into_iter().map(|l| format!("after the crash of {}: {l}", s.name)));
        }
    }
    let h = health(cx.api).await;
    if h.status == "FAIL" {
        problems.extend(h.detail.into_iter().take(3).map(|d| format!("after all crashes: {d}")));
    }
    info.push(format!("services: {}", states(cx.st)));
    Ok(verdict(problems, info))
}

async fn store_restart(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    for x in probe(cx, &tag, 0, true).await {
        problems.push(format!("before any restart: {x}"));
    }
    if !problems.is_empty() {
        return Ok(verdict(problems, info));
    }
    let cat = catalog(cx.api).await?;
    let lists: Vec<String> = cat
        .get("contexts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|c| c.get("queries").and_then(Value::as_array).cloned().unwrap_or_default())
        .filter(|q| q.get("kind").and_then(Value::as_str) == Some("list"))
        .filter_map(|q| q.get("path").and_then(Value::as_str).map(|p| p.trim_start_matches('/').to_string()))
        .collect();
    let svcs = services(cx.st)?;
    for (i, s) in svcs.iter().filter(|s| !s.app).enumerate() {
        // Quiet first, so nothing in flight is mistaken for a loss or a replay.
        let start = Instant::now();
        let mut before = snapshot(cx.api, &lists, cx.mock).await;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let next = snapshot(cx.api, &lists, cx.mock).await;
            if next == before || start.elapsed() >= Duration::from_secs(90) {
                before = next;
                break;
            }
            before = next;
        }
        let c = container(cx.st, &s.name)?;
        let started = inspect(&c, "{{.State.StartedAt}}");
        let since = now_stamp();
        docker(&["restart", &c])?;
        if !wait_container(&c, &started, Duration::from_secs(120)).await {
            problems.push(format!("harness: {} did not come back from docker restart", s.name));
            continue;
        }
        if let Err(e) = ready(cx, Duration::from_secs(180)).await {
            problems.push(format!("after the restart of {} the api is not ready: {e} ({})", s.name, states(cx.st)));
            continue;
        }
        // The app may need a moment to reconnect; the state itself must be what it was.
        let watch = Instant::now();
        let mut last = Vec::new();
        let mut settled_at = None;
        while watch.elapsed() < Duration::from_secs(40) {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let now = snapshot(cx.api, &lists, cx.mock).await;
            last = differences(&before, &now);
            if last.is_empty() {
                settled_at.get_or_insert(watch.elapsed());
                if watch.elapsed() - settled_at.unwrap() >= Duration::from_secs(8) {
                    break;
                }
            } else if settled_at.is_some() {
                break;
            }
        }
        for d in last.into_iter().take(4) {
            let what = if d.starts_with("the event window") { "F6: events were lost or written again" } else { "the state differs" };
            problems.push(format!("after the restart of {} ({}): {what}: {d}", s.name, s.image));
        }
        let silent = probe(cx, &tag, i + 1, true).await;
        if !silent.is_empty() {
            // A feed that ended with the store must not hide behind a health surface that still reads OK.
            let h = get_json(cx, "health", Duration::from_secs(5)).await.map(|x| brief(&x.2, 300)).unwrap_or_default();
            for x in silent {
                problems.push(format!("F6: after the restart of {} ({}) a subscription no longer follows new events: {x}. /health meanwhile: {h}", s.name, s.image));
            }
            info.extend(app_log_about(cx.st, &since, ERROR_WORDS, 3).into_iter().map(|l| format!("after the restart of {}: {l}", s.name)));
        }
        info.push(format!("restarted {} ({})", s.name, s.image));
    }
    let h = health(cx.api).await;
    if h.status == "FAIL" {
        problems.extend(h.detail.into_iter().take(3).map(|d| format!("after the store restarts: {d}")));
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- F8: the search page re-check

/// Copies flip between available and on-loan while searches filter on the status: a page read without the
/// re-check returns a row that no longer matches. A FAIL is conclusive, a PASS only says none was seen.
async fn search_recheck(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let word = format!("ctrecheck{tag}");
    const COPIES: usize = 40;
    let sent = fire_all(
        cx.api,
        (0..COPIES)
            .map(|k| {
                let mut c = copy_body(&tag, k);
                c["title"] = json!(format!("{word} Band {k}"));
                ("circulation/add-copy".to_string(), c)
            })
            .collect(),
    )
    .await;
    let ids: Vec<String> = sent.iter().filter_map(|s| s.id.clone()).collect();
    if ids.len() < COPIES || wait_total(cx, &format!("circulation/search-catalog?q={word}&pageSize=1"), |n| n == COPIES as u64, Duration::from_secs(90)).await.is_none() {
        problems.push(format!("setup: {} of {COPIES} copies accepted, search-catalog?q={word} holds {:?}", ids.len(), total(cx, &format!("circulation/search-catalog?q={word}&pageSize=1")).await));
        return Ok(verdict(problems, info));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let flips = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for w in 0..8usize {
        let (api, stop, flips, mine, tag) = (cx.api.clone(), stop.clone(), flips.clone(), ids.iter().skip(w).step_by(8).cloned().collect::<Vec<_>>(), tag.clone());
        tasks.push(tokio::spawn(async move {
            let mut errors = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                for id in &mine {
                    let out = fire(&api, "circulation/check-out-copy", &json!({ "id": id, "readerId": format!("ct-reader-{tag}"), "email": "ct@example.org", "dueAt": "2099-03-01T17:00:00Z", "remindAt": "2099-02-26T08:00:00Z" })).await;
                    let back = fire(&api, "circulation/shelve-copy", &json!({ "id": id })).await;
                    flips.fetch_add(2, Ordering::Relaxed);
                    for s in [out, back] {
                        if s.broken() && errors.len() < 3 {
                            errors.push(format!("POST {} answered {}: {}", s.path, s.status, s.raw));
                        }
                    }
                }
            }
            errors
        }));
    }
    let searches = Arc::new(AtomicUsize::new(0));
    let bad: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut readers = Vec::new();
    for r in 0..8usize {
        let (api, stop, searches, bad, word) = (cx.api.clone(), stop.clone(), searches.clone(), bad.clone(), word.clone());
        readers.push(tokio::spawn(async move {
            let want = if r % 2 == 0 { "available" } else { "on-loan" };
            while !stop.load(Ordering::Relaxed) {
                let q = format!("circulation/search-catalog?q={word}&status={want}&pageSize=50");
                if let Ok(a) = api.get(&q).await {
                    searches.fetch_add(1, Ordering::Relaxed);
                    if a.status >= 500 {
                        bad.lock().unwrap().push(format!("GET {q} answered {}: {}", a.status, brief(&a.raw, 200)));
                        continue;
                    }
                    for row in items(&a.body) {
                        let status = row.get("status").and_then(Value::as_str);
                        let title = row.get("title").and_then(Value::as_str).unwrap_or("");
                        if status != Some(want) || !title.contains(&word) {
                            let mut b = bad.lock().unwrap();
                            if b.len() < 50 {
                                b.push(format!("GET search-catalog?q=..&status={want} returned a row with status {status:?} (title {title:?}, id {})", row.get("id").cloned().unwrap_or(Value::Null)));
                            }
                        }
                    }
                }
            }
        }));
    }
    tokio::time::sleep(Duration::from_secs(20)).await;
    stop.store(true, Ordering::Relaxed);
    for t in tasks {
        for e in t.await.unwrap_or_default() {
            problems.push(e);
        }
    }
    for r in readers {
        let _ = r.await;
    }
    let bad = bad.lock().unwrap().clone();
    let n = bad.len();
    for b in bad.into_iter().take(5) {
        problems.push(format!("F8: {b}"));
    }
    if n > 5 {
        problems.push(format!("F8: {n} such rows in all (capped at 50)"));
    }
    info.push(format!(
        "{} searches against {} status flips in 20 s, {n} rows that did not match their filter. A PASS is weak evidence: the race window is a few milliseconds per search",
        searches.load(Ordering::Relaxed),
        flips.load(Ordering::Relaxed)
    ));
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- F7: facets count strings only

async fn facets(cx: &Ctx<'_>) -> Result<Outcome> {
    if cx.app != "search" {
        return Ok(skip("needs a facet on an array field: run it with --app search (library's facets are plain strings, a non-string value never passes the command)"));
    }
    reset(cx).await?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let tag = tag();
    let word = format!("ctfacet{tag}");
    let code = format!("CT-{tag}");
    let row = |i: usize, codes: Value| {
        json!({ "slug": format!("ct-facet-{tag}-{i}"), "name": format!("{word} Firma {i} GmbH"), "city": "Altrup", "district": "ML", "branchCodes": codes,
            "branchTitles": ["Mechanik"], "description": "Drehteile und Baugruppen", "lat": 51.2986, "lng": -12.3269, "listedOn": "2026-01-01" })
    };
    let plain = post(cx, "listing/list-company", row(0, json!([code]))).await;
    if !plain.ok() {
        problems.push(format!("setup: POST list-company answered {}: {}", plain.status, plain.raw));
        return Ok(verdict(problems, info));
    }
    let odd = json!([code, 7, true, null, 3.5, { "x": format!("CT-OBJ-{tag}") }]);
    let mixed = post(cx, "listing/list-company", row(1, odd)).await;
    if mixed.broken() {
        problems.push(format!("POST list-company with non-string branch codes answered {}: {}", mixed.status, mixed.raw));
        return Ok(verdict(problems, info));
    }
    if !mixed.ok() {
        // The door holds the rule (E4 at input): that path is proven. The store path below still
        // has to prove the facet code itself, where a bad value sits in the store.
        info.push(format!(
            "list-company refuses a non-string item in branchCodes ({}: {}): the command holds E4",
            mixed.status,
            brief(&mixed.raw, 160)
        ));
    }
    let Some(e) = esdb_of(cx.st)? else {
        info.push("no EventSourcingDB in the stack: a value behind the app's back needs one (the PG event store has no black-box write)".into());
        return Ok(verdict(problems, info));
    };
    let Some(model) = store_event_of(cx, &e, &tag, "listed").await? else {
        info.push("no EventSourcingDB in the stack: a value behind the app's back needs one (the PG event store has no black-box write)".into());
        return Ok(verdict(problems, info));
    };
    // One listed event with junk in branchCodes, written behind the app's back: the facet code
    // must count the one string value and skip every non-string item. The payload is patched at
    // the depth the generator keeps it (data or data.payload), so the projection accepts it.
    let payload_path: Vec<&str> = if model.pointer("/data/payload").is_some() { vec!["payload"] } else { vec![] };
    let mut bad = model.get("data").cloned().unwrap_or(Value::Object(Default::default()));
    let bad_id = format!("ct-facet-bad-{tag}");
    {
        let mut cur = &mut bad;
        for p in &payload_path {
            cur = cur.get_mut(*p).expect("payload key seen before");
        }
        if let Value::Object(m) = cur {
            m.insert("id".into(), json!(bad_id));
            m.insert("slug".into(), json!(bad_id));
            m.insert("branchCodes".into(), json!([code, 7, true, null, 3.5]));
        }
    }
    let written = esdb_write_raw(cx, &e, json!({
        "source": model.get("source").cloned().unwrap_or(json!("https://esdm.io/bench")),
        "subject": format!("{}/{bad_id}", subject_parent(&model)),
        "type": model.get("type").cloned().unwrap_or(json!("directory.listing.company.listed")),
        "data": bad
    }))
    .await?;
    match written {
        Err(x) => info.push(format!(
            "the event store refused the listed event with a non-string branchCodes item ({x}): the store holds E4"
        )),
        Ok(id) => {
            // First see how the runtime takes the bad event: a decode error must halt (1002 D7),
            // which is the read side holding E4; only a runtime that accepts the event reaches
            // the facet code.
            tokio::time::sleep(Duration::from_secs(20)).await;
            let halted = halted_subscriptions(cx).await.unwrap_or_default();
            let on_bad = halted.iter().any(|h| h.pointer("/event/id").and_then(Value::as_str) == Some(id.as_str()));
            if on_bad {
                info.push(format!(
                    "the projection halted on the bad event ({}) instead of storing it: the read side holds E4 (1002 D7): {}",
                    id,
                    halted.iter().map(|h| format!("{} on event {} attempts {:?}", h.get("id").and_then(Value::as_str).unwrap_or("?"), h.pointer("/event/id").and_then(Value::as_str).unwrap_or("?"), h.get("attempts"))).collect::<Vec<_>>().join(", ")
                ));
            } else if wait_total(cx, "listing/find-companies?pageSize=1", |n| n >= 3, Duration::from_secs(60)).await.is_none() {
                problems.push(format!(
                    "F7: a listed event with junk in branchCodes never reached find-companies (total {:?}) and no subscription halted on it: it was skipped silently",
                    total(cx, "listing/find-companies?pageSize=1").await
                ));
            } else {
                let mut seen = Vec::new();
                for (path, q) in [("the plain list", "listing/find-companies?pageSize=50".to_string()), ("the word search", format!("listing/find-companies?q={word}&pageSize=50"))] {
                    let Some(a) = get_json(cx, &q, Duration::from_secs(10)).await else {
                        problems.push(format!("F7: GET {q} did not answer"));
                        continue;
                    };
                    let values = a.1.pointer("/facets/branchCodes").and_then(Value::as_array).cloned().unwrap_or_default();
                    for v in &values {
                        let value = v.get("value").cloned().unwrap_or(Value::Null);
                        if value.as_str() != Some(code.as_str()) {
                            problems.push(format!("F7 (store path): {path} counts the facet value {value} (only the string {code:?} was stored as a string): {}", Value::Array(values.clone())));
                            break;
                        }
                    }
                    // The store path must count the bad event's single string item; the exact
                    // total depends on whether the HTTP junk row landed, so it is only reported.
                    let count = values.iter().find(|v| v.get("value").and_then(Value::as_str) == Some(code.as_str())).and_then(|v| v.get("count")).and_then(Value::as_u64);
                    if count != Some(if mixed.ok() { 3 } else { 2 }) {
                        problems.push(format!("F7 (store path): {path} counts {code:?} {count:?} times, expected {}: {}", if mixed.ok() { 3 } else { 2 }, Value::Array(values.clone())));
                    }
                    seen.push(format!("{path}: {}", Value::Array(values)));
                }
                info.push(format!("bad event {id} written behind the app's back; facets: {}", seen.join("; ")));
            }
        }
    }
    if wait_total(cx, "listing/find-companies?pageSize=1", |n| n >= 1, Duration::from_secs(60)).await.is_none() {
        problems.push(format!("the plain company never reached find-companies (total {:?})", total(cx, "listing/find-companies?pageSize=1").await));
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- readiness

/// Boots the app and reads `/health/ready` on a fresh connection every few milliseconds. Before
/// the first 200 only a refused connection or a 503 is allowed; after it every request answers.
async fn readiness(cx: &Ctx<'_>) -> Result<Outcome> {
    let mut problems = Vec::new();
    let mut info = Vec::new();
    let client = reqwest::Client::builder().pool_max_idle_per_host(0).timeout(Duration::from_secs(10)).build()?;
    let no_route = client.get(format!("{}{}", cx.base, stack::READY)).send().await.is_ok_and(|r| r.status().as_u16() == 404);
    let route = if no_route { stack::OLD_READY } else { stack::READY };
    if no_route {
        info.push(format!("the app has no {} (R9-8), so {route} is read as before", stack::READY));
    }
    let cat = catalog(cx.api).await.ok();
    let list: Option<String> = cat.as_ref().and_then(|c| {
        c.get("contexts")?.as_array()?.iter().flat_map(|c| c.get("queries").and_then(Value::as_array).cloned().unwrap_or_default()).find(|q| q.get("kind").and_then(Value::as_str) == Some("list")).and_then(|q| q.get("path").and_then(Value::as_str).map(|p| p.trim_start_matches('/').to_string()))
    });
    // A create of the catalog with plausible fields: ready means a command is served too, not only reads.
    let create: Option<(String, Value)> = cat.as_ref().and_then(|c| {
        c.get("contexts")?.as_array()?.iter().flat_map(|c| c.get("commands").and_then(Value::as_array).cloned().unwrap_or_default()).find(|c| c.get("lifecycle").and_then(Value::as_str) == Some("create")).map(|c| {
            let path = c.get("path").and_then(Value::as_str).unwrap_or("").trim_start_matches('/').to_string();
            let body: serde_json::Map<String, Value> = c
                .get("fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|f| {
                    let n = f["name"].as_str().unwrap_or("");
                    (n.to_string(), plausible_named(n, f["type"].as_str().unwrap_or("string"), "ready"))
                })
                .collect();
            (path, Value::Object(body))
        })
    });
    for pass in ["a cold boot (stores and app)", "a restart of the app's services"] {
        if pass.starts_with("a cold") {
            let _ = stack::down(cx.st, &[]);
            stack::make_memory_dirs(cx.st)?;
            let st = cx.st;
            let project = st.project.clone();
            let dir = st.compose_dir.clone();
            // `up` runs beside the polling, so the first answers are seen as they come.
            let up = tokio::task::spawn_blocking(move || Command::new("docker").args(["compose", "-p", &project, "-f", "compose.bench.yaml", "up", "-d"]).current_dir(dir).output());
            let r = watch_boot(cx, &client, route, (list.as_deref(), create.as_ref()), pass, &mut problems, &mut info).await;
            let _ = up.await;
            r?;
        } else {
            let ids = kill_app(cx.st)?;
            let ids2 = ids.clone();
            let up = tokio::task::spawn_blocking(move || start_containers(&ids2));
            let r = watch_boot(cx, &client, route, (list.as_deref(), create.as_ref()), pass, &mut problems, &mut info).await;
            let _ = up.await;
            r?;
        }
    }
    ready(cx, cx.boot_timeout).await?;
    Ok(verdict(problems, info))
}

async fn watch_boot(cx: &Ctx<'_>, client: &reqwest::Client, route: &str, (list, create): (Option<&str>, Option<&(String, Value)>), pass: &str, problems: &mut Vec<String>, info: &mut Vec<String>) -> Result<()> {
    let url = format!("{}{route}", cx.base);
    let start = Instant::now();
    let mut before: BTreeMap<String, usize> = BTreeMap::new();
    loop {
        if start.elapsed() >= cx.boot_timeout {
            bail!("{pass}: {route} never answered 200 within {} s", cx.boot_timeout.as_secs());
        }
        match client.get(&url).send().await {
            Ok(r) if r.status().as_u16() == 200 => break,
            Ok(r) => *before.entry(r.status().as_u16().to_string()).or_insert(0) += 1,
            Err(_) => *before.entry("no answer".into()).or_insert(0) += 1,
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let ready_s = start.elapsed().as_secs_f64();
    for (status, n) in &before {
        if status != "no answer" && status != "503" {
            problems.push(format!("{pass}: {route} answered {status} {n} times before it was ready, the rule allows only 503 (or no answer)"));
        }
    }
    // Right after the first 200: bursts on fresh connections, every one must be served.
    let mut failures: BTreeMap<String, usize> = BTreeMap::new();
    let mut sent = 0;
    for round in 0..15 {
        let mut handles = Vec::new();
        for k in 0..24usize {
            let client = client.clone();
            let mut post: Option<String> = None;
            let path = match (k % 4, list, create) {
                (1, Some(l), _) => format!("{}/{l}?pageSize=1", cx.base),
                (2, _, _) => format!("{}/health", cx.base),
                (3, _, Some((p, body))) => {
                    let mut b = body.clone();
                    if b.get("id").is_some() {
                        b["id"] = json!(format!("ct-ready-{round}-{k}-{}", tag()));
                    }
                    post = Some(b.to_string());
                    format!("{}/{p}", cx.base)
                }
                _ => url.clone(),
            };
            handles.push(tokio::spawn(async move {
                let sent = match post {
                    Some(b) => client.post(&path).header("content-type", "application/json").body(b).send().await,
                    None => client.get(&path).send().await,
                };
                match sent {
                    Ok(r) if r.status().as_u16() < 500 => None,
                    Ok(r) => Some(format!("{} from {}", r.status().as_u16(), path.rsplit('/').next().unwrap_or(""))),
                    Err(e) => Some(format!("no answer from {} ({})", path.rsplit('/').next().unwrap_or(""), if e.is_connect() { "connection refused or reset" } else if e.is_timeout() { "timeout" } else { "broken answer" })),
                }
            }));
        }
        for h in handles {
            sent += 1;
            if let Ok(Some(f)) = h.await {
                *failures.entry(f).or_insert(0) += 1;
            }
        }
        if round < 14 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    if !failures.is_empty() {
        problems.push(format!(
            "{pass}: in the 3 s after the first 200 from {route}, {} of {sent} requests failed: {}. Ready was reported before every server process listened and could serve a command",
            failures.values().sum::<usize>(),
            failures.iter().map(|(k, v)| format!("{v} x {k}")).collect::<Vec<_>>().join(", ")
        ));
    }
    info.push(format!(
        "{pass}: ready after {ready_s:.1} s; before that: {}; {sent} requests after it, {} failed",
        if before.is_empty() { "nothing".to_string() } else { before.iter().map(|(k, v)| format!("{v} x {k}")).collect::<Vec<_>>().join(", ") },
        failures.values().sum::<usize>()
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn mongo_row_refusals_see_updates_and_inline_inserts_once() {
        use super::*;
        let rels = vec!["app.rm_titles".to_string()];
        let update_write = r#"{"c":"WRITE","msg":"Slow query","attr":{"type":"update","ns":"app.rm_titles","command":{"q":{"_id":"b"},"u":{"$set":{"title":"tok-x"}},"upsert":true},"ok":0,"errCode":121,"durationMillis":1162}}"#;
        let update_command = r#"{"c":"COMMAND","msg":"Slow query","attr":{"type":"command","ns":"app.rm_titles","command":{"update":"rm_titles","ordered":true},"durationMillis":1163}}"#;
        let inline_insert = r#"{"c":"COMMAND","msg":"Slow query","attr":{"type":"command","ns":"app.rm_titles","command":{"insert":"rm_titles","documents":[{"title":"tok-y"}]},"durationMillis":1130}}"#;
        let log = [update_write, update_command, inline_insert].join("\n");
        assert_eq!(count_mongo_row_refusals(&log, &rels, "tok-x"), 1);
        assert_eq!(count_mongo_row_refusals(&log, &rels, "tok-y"), 1);
        assert_eq!(count_mongo_row_refusals(&log, &rels, "tok-z"), 0);
        assert_eq!(count_mongo_refusals(&log, &rels), 2);
    }

    use super::*;

    #[test]
    fn the_schema_forbids_the_token_at_every_level_and_never_refers_to_itself() {
        let s = schema_without("tok", 3);
        let text = s.to_string();
        assert!(!text.contains("$ref"));
        assert_eq!(text.matches("\"const\":\"tok\"").count(), 15);
        assert_eq!(s["type"], "object");
        assert!(s.get("properties").is_some());
    }

    #[test]
    fn mongo_refusals_count_only_slow_writes_on_the_poisoned_collection() {
        let log = [
            r#"{"c":"COMMAND","msg":"Slow query","attr":{"command":{"update":"rm_readers"},"durationMillis":2100}}"#,
            r#"{"c":"WRITE","msg":"Slow query","attr":{"type":"update","ns":"app.rm_readers","durationMillis":2100}}"#,
            r#"{"c":"COMMAND","msg":"Slow query","attr":{"command":{"insert":"rm_readers"},"durationMillis":1900}}"#,
            r#"{"c":"COMMAND","msg":"Slow query","attr":{"command":{"update":"rm_titles"},"durationMillis":2100}}"#,
            r#"{"c":"COMMAND","msg":"Slow query","attr":{"command":{"update":"rm_readers"},"durationMillis":120}}"#,
            "not json",
        ]
        .join("\n");
        assert_eq!(count_mongo_refusals(&log, &["app.rm_readers".to_string()]), 2);
    }

    #[test]
    fn a_refusal_has_the_time_of_the_store_and_not_of_a_late_log() {
        let mongo = RowPoison::Mongo { svc: "readstore".into(), rels: vec!["app.rm_titles".into()] };
        let log = [
            r#"2026-12-07T19:53:22.840512345Z {"c":"WRITE","msg":"Slow query","attr":{"type":"update","ns":"app.rm_titles","errCode":121,"durationMillis":1162}}"#,
            r#"2026-12-07T19:53:24.300000000Z {"t":{"$date":"2026-12-07T20:53:22.841+01:00"},"c":"COMMAND","msg":"Slow query","attr":{"command":{"update":"rm_titles"},"durationMillis":1163}}"#,
            r#"2026-12-07T19:53:23.000000000Z {"c":"COMMAND","msg":"Slow query","attr":{"command":{"update":"rm_readers"},"durationMillis":1163}}"#,
        ]
        .join("\n");
        let times: Vec<String> = mongo.times_in(&log).unwrap().iter().map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).collect();
        assert_eq!(times, ["2026-12-07T19:53:22.841Z"]);
        let pg = RowPoison::Pg { pg: Pg { svc: "db".into(), user: "app".into(), db: "app".into() }, rels: vec!["public.rm_titles".into()] };
        let log = "2026-12-07T19:53:24.450000000Z 2026-12-07 19:53:24.449 UTC [80] LOG:  ct-poison-fail ct-crash-1 rm_titles (a)\n2026-12-07T19:53:24.451000000Z 2026-12-07 19:53:24.450 UTC [80] ERROR:  ct-poison: row refused by the contract test";
        assert_eq!(pg.times_in(log).unwrap().len(), 1);
    }

    #[test]
    fn the_trigger_matches_text_and_bytea_and_logs_before_it_raises() {
        let f = pg_trigger_function("ct_poison_event", "ct-pm-1", Some("fine[-_. ]?charged"), 0);
        assert!(f.contains("position('ct-pm-1' in t)") && f.contains(&hex("ct-pm-1")));
        assert!(f.contains("t ~* 'fine[-_. ]?charged'"));
        assert!(f.find("RAISE LOG").unwrap() < f.find("RAISE EXCEPTION").unwrap());
        assert!(!pg_trigger_function("x", "t", None, 3).contains("~*"));
    }

    #[test]
    fn every_check_names_its_rule() {
        for c in CHECKS {
            let (rule, catches) = describe(c);
            assert!(!rule.is_empty() && !catches.is_empty(), "{c}");
        }
    }

    #[test]
    fn the_validator_burns_only_when_asked() {
        assert!(mongo_validator("t", 0).contains("false, true]"));
        assert!(mongo_validator("t", 4).contains("$range: [0, 4]"));
    }
}
