//! The bench of the catalog checks: one running stack that many checks share, the stores behind it,
//! one-off containers for start failures, and a collector that says what was expected and what was seen.

use super::super::*;
use crate::mock::Behaviour;

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    /// Empty stores, every role running, nothing sent yet.
    Clean,
    /// Running and healthy, with the data of earlier checks.
    Used,
    /// Left as a check with a name of its own prepared it.
    Named(&'static str),
    Dirty,
}

pub struct Lab<'a> {
    pub cx: Ctx<'a>,
    pub target: &'a str,
    pub workspace: std::path::PathBuf,
    pub stores: Stores,
    stage: Mutex<Stage>,
    seen: Mutex<BTreeMap<&'static str, Value>>,
    counter: AtomicUsize,
}

#[derive(Debug, Clone)]
pub struct Ans {
    pub status: u16,
    pub body: Value,
    pub raw: String,
    pub headers: BTreeMap<String, String>,
    pub secs: f64,
}

impl Ans {
    pub async fn of(req: reqwest::RequestBuilder) -> Ans {
        let t = Instant::now();
        let (status, raw, headers) = match req.send().await {
            Ok(r) => {
                let headers = r.headers().iter().map(|(k, v)| (k.to_string(), String::from_utf8_lossy(v.as_bytes()).to_string())).collect();
                (r.status().as_u16(), r.text().await.unwrap_or_default(), headers)
            }
            Err(e) => {
                let mut root: &dyn std::error::Error = &e;
                while let Some(next) = root.source() {
                    root = next;
                }
                (0, format!("no answer after {:.0} s: {root}", t.elapsed().as_secs_f64()), BTreeMap::new())
            }
        };
        Ans { status, body: serde_json::from_str(&raw).unwrap_or(Value::Null), raw, headers, secs: t.elapsed().as_secs_f64() }
    }
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn code(&self) -> &str {
        self.body.pointer("/details/errorCode").and_then(Value::as_str).unwrap_or("")
    }
    pub fn error(&self) -> &str {
        self.body.get("error").and_then(Value::as_str).unwrap_or("")
    }
    pub fn message(&self) -> &str {
        self.body.get("message").and_then(Value::as_str).unwrap_or("")
    }
    pub fn id(&self) -> String {
        self.body.get("id").and_then(Value::as_str).unwrap_or("").to_string()
    }
    pub fn items(&self) -> Vec<Value> {
        self.body.get("items").and_then(Value::as_array).cloned().unwrap_or_default()
    }
    pub fn show(&self) -> String {
        format!("{} {}", self.status, brief(&self.raw, 260))
    }
}

/// Collects differences: every line names what was expected and what was seen.
#[derive(Default)]
pub struct Found {
    pub problems: Vec<String>,
    pub info: Vec<String>,
}

impl Found {
    pub fn want(&mut self, ok: bool, what: &str, expected: &str, saw: impl std::fmt::Display) {
        if !ok {
            self.problems.push(format!("{what}: expected {expected}, saw {}", brief(&saw.to_string(), 500)));
        }
    }
    pub fn eq(&mut self, what: &str, expected: Value, saw: &Value) {
        self.want(&expected == saw, what, &brief(&expected.to_string(), 400), saw);
    }
    pub fn same<T: PartialEq + std::fmt::Debug>(&mut self, what: &str, expected: T, saw: T) {
        let text = format!("{saw:?}");
        self.want(expected == saw, what, &brief(&format!("{expected:?}"), 400), text);
    }
    /// A step of the setup: without it the check says nothing about the rule.
    pub fn setup(&mut self, what: &str, a: &Ans) -> bool {
        if !a.ok() {
            self.problems.push(format!("setup: {what}: expected 200, saw {}", a.show()));
        }
        a.ok()
    }
    /// An error answer in the envelope of blueprint section 2.
    pub fn refusal(&mut self, what: &str, a: &Ans, status: u16, error: &str, code: &str) {
        let good = a.status == status && a.error() == error && a.code() == code && a.body.get("message").is_some_and(Value::is_string);
        self.want(good, what, &format!("{status} {{error: {error}, message, details: {{errorCode: {code}}}}}"), a.show());
    }
    pub fn note(&mut self, s: impl Into<String>) {
        self.info.push(s.into());
    }
    /// A race that went wrong five times is proven wrong: more rounds only cost time.
    pub fn proven(&mut self, round: usize) -> bool {
        let enough = self.problems.len() >= 5;
        if enough {
            self.note(format!("stopped before round {round}"));
        }
        enough
    }
    pub fn done(self) -> Result<Outcome> {
        Ok(verdict(self.problems, self.info))
    }
}

/// One event as the store holds it, whatever the store.
#[derive(Debug, Clone)]
pub struct StoredEvent {
    pub id: String,
    pub subject: String,
    pub ty: String,
    pub source: String,
    pub payload: Value,
    pub correlation: Option<String>,
    pub causation: Option<String>,
    pub time: String,
    pub raw: Value,
}

impl StoredEvent {
    pub fn position(&self) -> i64 {
        self.id.parse().unwrap_or(-1)
    }
    pub fn is(&self, name: &str) -> bool {
        self.ty.rsplit('.').next() == Some(name)
    }
    /// The last segment of the subject: the id of the aggregate.
    pub fn of(&self, id: &str) -> bool {
        self.subject.rsplit('/').next() == Some(id)
    }
    pub fn millis(&self) -> i64 {
        chrono::DateTime::parse_from_rfc3339(&self.time).map(|t| t.timestamp_millis()).unwrap_or(0)
    }
}

/// What a role starts with instead of its right settings.
#[derive(Debug, Clone)]
pub enum Wrong {
    EventStoreLogin,
    ReadStoreLogin,
    Host(String),
    Database(String),
}

pub struct OneOff {
    pub case: String,
    pub role: String,
    pub id: String,
}

pub struct Ended {
    /// None: still running when the time was up.
    pub code: Option<i64>,
    pub log: String,
}

/// Path, body as it is sent, one more header.
pub type RawCall = (String, String, Option<(String, String)>);

/// Seconds between SIGTERM and SIGKILL for a container that a check stops.
pub const STOP_PATIENCE: &str = "30";

pub const WRONG_SECRET: &str = "ct-wrong-secret-0123456789-abcdefghijkl";

fn text_of(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| v.pointer(k)).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from)
}

fn inner_payload(data: &Value) -> Value {
    match data.get("payload") {
        Some(p) if p.is_object() && data.as_object().is_some_and(|o| o.len() <= 2) => p.clone(),
        _ => data.clone(),
    }
}

fn from_esdb(p: &Value) -> StoredEvent {
    let data = p.get("data").cloned().unwrap_or(Value::Null);
    StoredEvent {
        id: text_of(p, &["/id"]).unwrap_or_default(),
        subject: text_of(p, &["/subject"]).unwrap_or_default(),
        ty: text_of(p, &["/type"]).unwrap_or_default(),
        source: text_of(p, &["/source"]).unwrap_or_default(),
        payload: inner_payload(&data),
        correlation: text_of(&data, &["/nimbusMeta/correlationid", "/nimbusMeta/correlationId"]),
        causation: text_of(&data, &["/nimbusMeta/causationid", "/nimbusMeta/causationId", "/nimbusMeta/causation"]),
        time: text_of(p, &["/time"]).unwrap_or_default(),
        raw: p.clone(),
    }
}

/// Where a generator keeps the parts of an event whose column names are its own.
#[derive(Debug, Clone, PartialEq)]
struct Columns {
    /// One column with the whole subject, or the aggregate and its id in two.
    subject: Vec<&'static str>,
    ty: &'static str,
    data: &'static str,
}

impl Columns {
    /// An unknown table is an error of the harness: read as `no events` it would blame the app.
    fn of(have: &[String]) -> Result<Columns> {
        let one = |names: &[&'static str]| names.iter().copied().find(|n| have.iter().any(|h| h == n));
        let subject = one(&["subject"]).map(|s| vec![s]).or_else(|| Some(vec![one(&["aggregate"])?, one(&["aggregate_id"])?]));
        match (one(&["id"]), one(&["source"]), subject, one(&["type", "event"]), one(&["payload", "data"])) {
            (Some(_), Some(_), Some(subject), Some(ty), Some(data)) => Ok(Columns { subject, ty, data }),
            _ => bail!("the bench cannot read the table eventstore with the columns [{}]: it needs id, source, subject or aggregate and aggregate_id, type or event, payload or data", have.join(", ")),
        }
    }

    fn subject_of(&self, row: &Value) -> Result<String> {
        let parts = self.subject.iter().map(|c| row[*c].as_str().filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("a row of eventstore has no text in {c}: {row}"))).collect::<Result<Vec<_>>>()?;
        Ok(if parts.len() == 1 { parts[0].to_string() } else { format!("/{}", parts.join("/")) })
    }

    fn put_subject(&self, row: &mut serde_json::Map<String, Value>, subject: &str) {
        let id = subject.rsplit('/').next().unwrap_or(subject);
        match self.subject[..] {
            [one] => row.insert(one.into(), json!(subject)),
            _ => row.insert(self.subject[1].into(), json!(id)),
        };
    }
}

fn from_pg(c: &Columns, r: &Value) -> Result<StoredEvent> {
    let data = r[c.data].clone();
    Ok(StoredEvent {
        id: r["id"].to_string().trim_matches('"').to_string(),
        subject: c.subject_of(r)?,
        ty: text_of(r, &[&format!("/{}", c.ty)]).ok_or_else(|| anyhow!("a row of eventstore has no text in {}: {r}", c.ty))?,
        source: text_of(r, &["/source"]).unwrap_or_default(),
        payload: inner_payload(&data),
        correlation: text_of(r, &["/correlation", "/correlation_id"]).or_else(|| text_of(&data, &["/nimbusMeta/correlationid", "/metadata/correlationid"])),
        causation: text_of(r, &["/causation", "/causation_id"]).or_else(|| text_of(&data, &["/nimbusMeta/causationid", "/nimbusMeta/causation", "/metadata/causationid"])),
        time: text_of(r, &["/time", "/recorded_on"]).unwrap_or_default(),
        raw: r.clone(),
    })
}

/// The answer of read-events, one JSON document per line.
fn esdb_events(status: u16, text: &str) -> Result<Vec<StoredEvent>> {
    if status != 200 {
        bail!("read-events answered {status}: {}", brief(text, 200));
    }
    let mut out = Vec::new();
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(l).with_context(|| format!("read-events sent `{}`", brief(l, 200)))?;
        match v["type"].as_str() {
            Some("event") => out.push(from_esdb(&v["payload"])),
            Some("error") => bail!("read-events sent an error: {l}"),
            _ => {}
        }
    }
    Ok(out)
}

/// The same envelope around another payload.
fn wrapped(like: &Value, payload: &Value) -> Value {
    match like.get("payload") {
        Some(p) if p.is_object() && like.as_object().is_some_and(|o| o.len() <= 2) => {
            let mut out = like.clone();
            out["payload"] = payload.clone();
            out
        }
        _ => payload.clone(),
    }
}

/// A connection URL with another password, or None when it has no login.
fn url_password(v: &str, old: &str, new: &str) -> Option<String> {
    let at = v.find(&format!(":{old}@"))?;
    v[..at].contains("://").then(|| format!("{}:{new}@{}", &v[..at], &v[at + old.len() + 2..]))
}

/// A connection URL on another database, or None when its path is not `/db`.
fn url_database(v: &str, db: &str, to: &str) -> Option<String> {
    let (head, query) = v.split_once('?').map(|(h, q)| (h, format!("?{q}"))).unwrap_or((v, String::new()));
    let base = head.strip_suffix(&format!("/{db}"))?;
    (head.contains("://") && !head.starts_with("mongodb")).then(|| format!("{base}/{to}{query}"))
}

/// A MongoDB URL with a login.
pub fn mongo_login(v: &str, user: &str, password: &str) -> Option<String> {
    let rest = v.strip_prefix("mongodb://")?;
    let rest = rest.rsplit_once('@').map(|x| x.1).unwrap_or(rest);
    let (hosts, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let query: Vec<&str> = query.split('&').filter(|q| !q.is_empty() && !q.starts_with("authSource")).chain(["authSource=admin"]).collect();
    Some(format!("mongodb://{user}:{password}@{hosts}/{path}?{}", query.join("&")))
}

impl<'a> Lab<'a> {
    pub fn new(cx: Ctx<'a>, target: &'a str, workspace: std::path::PathBuf) -> Result<Lab<'a>> {
        let stores = Stores::detect(cx.st)?;
        if let Some(m) = cx.mock {
            m.lock().unwrap().record = true;
        }
        Ok(Lab { stores, cx, target, workspace, stage: Mutex::new(Stage::Dirty), seen: Mutex::new(BTreeMap::new()), counter: AtomicUsize::new(0) })
    }

    pub fn just_booted(&self) {
        *self.stage.lock().unwrap() = Stage::Clean;
    }

    pub fn spoiled(&self) {
        *self.stage.lock().unwrap() = Stage::Dirty;
    }

    pub fn is_pg(&self) -> bool {
        pg_of(self.cx.st).ok().flatten().is_some()
    }

    pub fn next(&self) -> usize {
        self.counter.fetch_add(1, Ordering::Relaxed)
    }

    /// A short word no other check of this run uses.
    pub fn tag(&self) -> String {
        format!("{}{}", tag(), self.next())
    }

    /// Stops everything, empties the stores. Nothing runs afterwards.
    pub fn wipe(&self) {
        self.mock(Behaviour::Normal);
        let _ = stack::compose(self.cx.st, &["kill"], false);
        for svc in [self.event_store(), self.read_store()].into_iter().flatten() {
            let _ = docker(&["rm", "-f", "-v", &self.refuser(&svc.name)]);
        }
        let _ = stack::down(self.cx.st, &[]);
        stack::track(self.cx.st);
    }

    async fn boot(&self) -> Result<()> {
        self.wipe();
        stack::compose(self.cx.st, &["up", "-d"], false)?;
        ready(&self.cx, self.cx.boot_timeout.min(Duration::from_secs(240))).await
    }

    /// A running stack with empty stores. The next check gets a new one, unless `keep` is called.
    pub async fn fresh(&self) -> Result<()> {
        let clean = *self.stage.lock().unwrap() == Stage::Clean;
        self.spoiled();
        if !clean {
            self.boot().await?;
        }
        Ok(())
    }

    /// A healthy running stack that may hold the data of other checks.
    pub async fn shared(&self) -> Result<()> {
        let dirty = *self.stage.lock().unwrap() == Stage::Dirty;
        if dirty {
            self.boot().await?;
        }
        self.keep();
        Ok(())
    }

    /// The stack is healthy again and may be shared.
    pub fn keep(&self) {
        *self.stage.lock().unwrap() = Stage::Used;
    }

    /// After a check: a shared stack that is no longer healthy is not handed on.
    pub async fn settle(&self) {
        if *self.stage.lock().unwrap() != Stage::Used {
            return;
        }
        let quiet = |l: &Vec<Value>| !l.is_empty() && l.iter().all(|e| e["state"] == "running");
        let h = self.health().await;
        if !h.ok() || h.body["haltedProcesses"].as_array().is_none_or(|l| !l.is_empty()) || !quiet(&self.subs().await) {
            self.spoiled();
        }
    }

    /// Starts only these services, with whatever the stores already hold.
    pub async fn up(&self, svcs: &[&str]) -> Result<()> {
        // One at a time: two services of one call still wait for each other.
        for svc in svcs {
            stack::compose(self.cx.st, &["up", "-d", "--no-deps", svc], false)?;
        }
        Ok(())
    }

    fn refuser(&self, svc: &str) -> String {
        format!("{}-refuse-{svc}", self.cx.st.project)
    }

    /// Empty stores, running and healthy, and no role of the app.
    pub async fn stores_only(&self) -> Result<()> {
        self.spoiled();
        self.wipe();
        let (es, rs) = (self.event_store()?.name, self.read_store()?.name);
        self.up(&[&es, &rs]).await?;
        for s in [&es, &rs] {
            if !wait_service_up(self.cx.st, s, Duration::from_secs(120)).await {
                bail!("{s} did not come up");
            }
        }
        Ok(())
    }

    pub async fn ready(&self) -> Result<()> {
        ready(&self.cx, self.cx.boot_timeout.min(Duration::from_secs(240))).await
    }

    pub fn at(&self, name: &'static str) -> bool {
        *self.stage.lock().unwrap() == Stage::Named(name)
    }

    pub fn leave_at(&self, name: &'static str) {
        *self.stage.lock().unwrap() = Stage::Named(name);
    }

    /// What an earlier check of this run saw in a scenario that several IDs judge.
    pub fn recall(&self, key: &'static str) -> Option<Value> {
        self.seen.lock().unwrap().get(key).cloned()
    }

    pub fn record(&self, key: &'static str, v: Value) -> Value {
        self.seen.lock().unwrap().insert(key, v.clone());
        v
    }

    // ---- HTTP

    pub async fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&str>, timeout: Duration) -> Ans {
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut r = self.cx.api.client.request(m, format!("{}/{path}", self.cx.base)).timeout(timeout);
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        if let Some(b) = body {
            r = r.header("content-type", "application/json").body(b.to_string());
        }
        Ans::of(r).await
    }

    pub async fn get(&self, path: &str) -> Ans {
        self.request("GET", path, &[], None, Duration::from_secs(20)).await
    }

    /// One command, sent once: a lost race is an answer here, not something to hide.
    pub async fn post(&self, path: &str, body: Value) -> Ans {
        self.request("POST", path, &[], Some(&body.to_string()), Duration::from_secs(30)).await
    }

    /// All commands at the same moment, answers in input order.
    pub async fn at_once(&self, cmds: Vec<(String, Value)>) -> Vec<Ans> {
        self.at_once_with(cmds.into_iter().map(|(path, body)| (path, body.to_string(), None)).collect()).await
    }

    pub async fn at_once_with(&self, calls: Vec<RawCall>) -> Vec<Ans> {
        let gate = Arc::new(tokio::sync::Barrier::new(calls.len().max(1)));
        let mut tasks = Vec::new();
        for (path, body, header) in calls {
            let (gate, client, url) = (gate.clone(), self.cx.api.client.clone(), format!("{}/{path}", self.cx.base));
            tasks.push(tokio::spawn(async move {
                gate.wait().await;
                let mut r = client.post(url).timeout(Duration::from_secs(60)).header("content-type", "application/json").body(body);
                if let Some((k, v)) = header {
                    r = r.header(k, v);
                }
                Ans::of(r).await
            }));
        }
        let mut out = Vec::new();
        for t in tasks {
            out.push(t.await.unwrap_or(Ans { status: 0, body: Value::Null, raw: "task failed".into(), headers: BTreeMap::new(), secs: 0.0 }));
        }
        out
    }

    pub async fn subs(&self) -> Vec<Value> {
        subscriptions(&self.cx).await
    }

    pub async fn sub(&self, id: &str) -> Value {
        self.subs().await.into_iter().find(|e| sid(e) == id).unwrap_or(Value::Null)
    }

    pub async fn health(&self) -> Ans {
        self.request("GET", "health", &[], None, Duration::from_secs(10)).await
    }

    /// Polls until `f` gives a value.
    pub async fn until<T>(&self, secs: u64, mut f: impl AsyncFnMut() -> Option<T>) -> Option<T> {
        let start = Instant::now();
        loop {
            if let Some(v) = f().await {
                return Some(v);
            }
            if start.elapsed() >= Duration::from_secs(secs) {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    pub async fn wait_state(&self, id: &str, state: &str, secs: u64) -> Value {
        let hit = self.until(secs, async || Some(self.sub(id).await).filter(|e| e.get("state").and_then(Value::as_str) == Some(state))).await;
        match hit {
            Some(e) => e,
            None => self.sub(id).await,
        }
    }

    pub async fn all_running(&self, secs: u64) -> Vec<Value> {
        let running = |l: &Vec<Value>| !l.is_empty() && l.iter().all(|e| e["state"] == "running");
        match self.until(secs, async || Some(self.subs().await).filter(running)).await {
            Some(l) => l,
            None => self.subs().await,
        }
    }

    /// The row of a list query with this id, once it is there.
    pub async fn row(&self, list: &str, id: &str, secs: u64) -> Option<Value> {
        self.until(secs, async || all_rows(&self.cx, list).await.into_iter().find(|r| r["id"] == id)).await
    }

    // ---- the stores

    pub async fn events(&self) -> Result<Vec<StoredEvent>> {
        if let Some(e) = esdb_of(self.cx.st)? {
            let r = reqwest::Client::new().post(format!("{}/api/v1/read-events", e.base)).bearer_auth(&e.token).header("content-type", "application/json").body(json!({ "subject": "/", "options": { "recursive": true } }).to_string()).timeout(Duration::from_secs(30)).send().await?;
            return esdb_events(r.status().as_u16(), &r.text().await?);
        }
        let columns = self.columns()?;
        let rows: Vec<Value> = serde_json::from_str(self.sql("SELECT coalesce(json_agg(row_to_json(e) ORDER BY id), '[]') FROM eventstore e")?.trim())?;
        rows.iter().map(|r| from_pg(&columns, r)).collect()
    }

    fn columns(&self) -> Result<Columns> {
        let have = self.sql("SELECT attname FROM pg_attribute WHERE attrelid = 'eventstore'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum")?;
        Columns::of(&have.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect::<Vec<_>>())
    }

    pub async fn events_of(&self, name: &str, id: &str) -> Result<Vec<StoredEvent>> {
        Ok(self.events().await?.into_iter().filter(|e| e.is(name) && e.of(id)).collect())
    }

    /// Waits for at least `n` events `name` of one aggregate.
    pub async fn wait_events(&self, name: &str, id: &str, n: usize, secs: u64) -> Result<Vec<StoredEvent>> {
        let hit = self.until(secs, async || self.events_of(name, id).await.ok().filter(|l| l.len() >= n)).await;
        match hit {
            Some(l) => Ok(l),
            None => self.events_of(name, id).await,
        }
    }

    /// Writes an event behind the app's back, with the envelope of `like`, as the next event of subject `id`; its id.
    pub async fn plant_event(&self, like: &StoredEvent, id: &str, payload: Value) -> Result<String> {
        let subject = format!("{}/{id}", like.subject.rsplit_once('/').map(|x| x.0).unwrap_or(""));
        if let Some(e) = esdb_of(self.cx.st)? {
            let event = json!({ "source": like.source, "subject": subject, "type": like.ty, "data": wrapped(&like.raw["data"], &payload) });
            return esdb_write(&self.cx, &e, event).await?.map_err(|x| anyhow!("the event store refused the planted event: {x}"));
        }
        let columns = self.columns()?;
        let mut row = like.raw.as_object().cloned().unwrap_or_default();
        for k in ["id", "hash", "predecessor_hash", "hash_version", "time", "recorded_on"] {
            row.remove(k);
        }
        row.insert(columns.data.into(), wrapped(&like.raw[columns.data], &payload));
        columns.put_subject(&mut row, &subject);
        if row.contains_key("playhead") {
            row.insert("playhead".into(), json!(self.events().await?.iter().filter(|e| e.subject == subject).count() + 1));
        }
        let cols = row.keys().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(", ");
        self.sql(&format!(
            "BEGIN; SELECT pg_advisory_xact_lock(4711); INSERT INTO eventstore ({cols}) SELECT {cols} FROM jsonb_populate_record(NULL::eventstore, $ct${}$ct$::jsonb); SELECT pg_notify('eventstore', ''); COMMIT",
            Value::Object(row)
        ))?;
        let planted = self.events().await?.into_iter().rev().find(|e| e.subject == subject).ok_or_else(|| anyhow!("the planted event is not in the table"))?;
        Ok(planted.id)
    }

    pub fn sql(&self, sql: &str) -> Result<String> {
        let pg = pg_of(self.cx.st)?.ok_or_else(|| anyhow!("no PostgreSQL service"))?;
        psql(&self.stores, &pg, sql)
    }

    /// Runs a script on the database `app` (as `d`); it prints one JSON value.
    pub fn js(&self, js: &str) -> Result<Value> {
        self.stores.mongo(&format!("const d = db.getSiblingDB('app'); {js}"))
    }

    pub fn docs(&self, collection: &str, filter: Value) -> Result<Vec<Value>> {
        let v = self.js(&format!("print(EJSON.stringify(d.getCollection('{collection}').find({filter}).toArray()))"))?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub fn doc(&self, collection: &str, id: &str) -> Result<Value> {
        Ok(self.docs(collection, json!({ "_id": id }))?.into_iter().next().unwrap_or(Value::Null))
    }

    pub fn put(&self, collection: &str, docs: &[Value]) -> Result<()> {
        self.js(&format!("for (const x of {}) d.getCollection('{collection}').replaceOne({{_id: x._id}}, x, {{upsert: true}}); print('{{}}')", json!(docs))).map(|_| ())
    }

    pub async fn wait_doc(&self, collection: &str, id: &str, secs: u64, good: impl Fn(&Value) -> bool) -> Value {
        match self.until(secs, async || self.doc(collection, id).ok().filter(|d| good(d))).await {
            Some(d) => d,
            None => self.doc(collection, id).unwrap_or(Value::Null),
        }
    }

    /// The saved position of a subscription.
    pub fn cursor(&self, id: &str) -> Result<Option<i64>> {
        Ok(self.doc("subscriptions", id)?.get("position").and_then(|p| p.as_i64().or_else(|| p.as_str()?.parse().ok())))
    }

    /// Waits until every saved position is at the newest event; a feed may save the position of events it does not take late.
    pub async fn caught_up(&self, secs: u64) -> bool {
        let Some(newest) = self.events().await.ok().and_then(|l| l.iter().map(StoredEvent::position).max()) else { return false };
        let at = |d: &Value| d["position"].as_i64().or_else(|| d["position"].as_str()?.parse().ok()).unwrap_or(-1);
        self.until(secs, async || self.docs("subscriptions", json!({})).ok().filter(|l| !l.is_empty() && l.iter().all(|d| at(d) >= newest))).await.is_some()
    }

    /// The index keys of a collection, `_id` left out: (name, key fields in order, the whole definition).
    pub fn indexes(&self, collection: &str) -> Result<Vec<(String, Vec<String>, Value)>> {
        let v = self.js(&format!("print(EJSON.stringify(d.getCollectionNames().includes('{collection}') ? d.getCollection('{collection}').getIndexes() : []))"))?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|i| (i["name"].as_str().unwrap_or("").to_string(), i["key"].as_object().map(|k| k.keys().cloned().collect()).unwrap_or_default(), i.clone()))
            .filter(|i: &(String, Vec<String>, Value)| i.0 != "_id_")
            .collect())
    }

    /// Refuses, in the read store, every document of a collection that does not meet `validator`; `None` lifts it.
    /// From then on the server also records every operation, so the refused writes can be counted.
    pub fn validate(&self, collection: &str, validator: Option<&str>) -> Result<()> {
        let v = validator.unwrap_or("{}");
        let r = self.js(&format!("d.setProfilingLevel(0); const r = d.runCommand({{collMod: '{collection}', validator: {v}, validationLevel: 'strict', validationAction: 'error'}}); d.setProfilingLevel({}); print(EJSON.stringify(r))", if validator.is_some() { 2 } else { 0 }))?;
        if r["ok"] != 1 {
            bail!("collMod on {collection}: {r}");
        }
        Ok(())
    }

    /// How many writes of a document holding `token` the server refused.
    pub fn refused(&self, collection: &str, token: &str) -> Result<usize> {
        let v = self.js(&format!(
            "print(JSON.stringify({{n: d.system.profile.find({{ns: 'app.{collection}', $or: [{{errCode: 121}}, {{op: 'insert', ninserted: 0}}]}}).toArray().filter(x => EJSON.stringify(x.command).includes({})).length}}))",
            json!(token)
        ))?;
        Ok(v["n"].as_u64().unwrap_or(0) as usize)
    }

    /// A script that runs beside the check, in the read store's container.
    pub fn js_beside(&self, js: &str) -> Result<std::process::Child> {
        let (svc, _) = self.stores.read.clone().ok_or_else(|| anyhow!("no read store"))?;
        let c = container(self.cx.st, &svc)?;
        Ok(Command::new("docker").args(["exec", &c, "mongosh", "--quiet", "--eval", &format!("const d = db.getSiblingDB('app'); {js}")]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()?)
    }

    // ---- services

    pub fn c(&self, svc: &str) -> Result<String> {
        container(self.cx.st, svc)
    }

    pub(super) fn event_store(&self) -> Result<Svc> {
        event_store(self.cx.st)
    }

    pub(super) fn read_store(&self) -> Result<Svc> {
        services(self.cx.st)?.into_iter().find(|s| s.image.starts_with("mongo")).ok_or_else(|| anyhow!("no MongoDB service"))
    }

    /// A role may take 8 s to end and then closes its stores: killed before that, it has not saved its cursors.
    pub fn stop(&self, svc: &str) -> Result<()> {
        docker(&["stop", "-t", STOP_PATIENCE, &self.c(svc)?]).map(|_| ())
    }

    /// Sends SIGTERM to a container: its exit code and the seconds until it ended, both by Docker's own clock.
    pub async fn end(&self, c: &str) -> Result<(i64, f64)> {
        let mut child = Command::new("docker")
            .args(["events", "--since", &now_stamp(), "--filter", &format!("container={c}"), "--filter", "event=kill", "--filter", "event=die", "--format", "{{.Action}} {{.TimeNano}} {{.Actor.Attributes.exitCode}}"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let out = child.stdout.take().ok_or_else(|| anyhow!("docker events has no output"))?;
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in std::io::BufRead::lines(std::io::BufReader::new(out)).map_while(Result::ok) {
                let _ = send.send(l);
            }
        });
        let stopped = docker(&["stop", "-t", "60", c]);
        let (mut asked, mut ended) = (None, None);
        while ended.is_none() {
            let Ok(line) = receive.recv_timeout(Duration::from_secs(20)) else { break };
            let mut p = line.split(' ');
            match (p.next(), p.next().and_then(|t| t.parse::<u64>().ok()), p.next().and_then(|c| c.parse::<i64>().ok())) {
                (Some("kill"), Some(t), _) => asked = asked.or(Some(t)),
                (Some("die"), Some(t), Some(code)) => ended = Some((t, code)),
                _ => {}
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        stopped?;
        match (asked, ended) {
            (Some(from), Some((to, code))) => Ok((code, to.saturating_sub(from) as f64 / 1e9)),
            _ => bail!("docker events did not tell when {c} was asked to stop and when it ended"),
        }
    }

    pub async fn start(&self, svc: &str) -> Result<()> {
        docker(&["start", &self.c(svc)?])?;
        if !wait_service_up(self.cx.st, svc, Duration::from_secs(120)).await {
            bail!("{svc} did not come up");
        }
        Ok(())
    }

    /// Restarts the named roles and waits until the app works again.
    pub async fn restart(&self, svcs: &[&str]) -> Result<()> {
        for s in svcs {
            self.stop(s)?;
        }
        for s in svcs {
            docker(&["start", &self.c(s)?])?;
        }
        ready(&self.cx, Duration::from_secs(120)).await
    }

    /// A container that has the store's name in the network and listens on nothing: connections are refused,
    /// while a stopped container would make the name unknown.
    pub fn refuse_as(&self, svc: &str) -> Result<String> {
        let net = inspect(&self.c(svc)?, "{{range $k, $v := .NetworkSettings.Networks}}{{$k}} {{end}}");
        let net = net.split_whitespace().next().ok_or_else(|| anyhow!("{svc} has no network"))?.to_string();
        let name = self.refuser(svc);
        let _ = docker(&["rm", "-f", &name]);
        docker(&["run", "-d", "--name", &name, "--label", &format!("com.docker.compose.project={}", self.cx.st.project), "--network", &net, "--network-alias", svc, "--entrypoint", "sleep", &self.read_store()?.image, "900"])?;
        Ok(name)
    }

    /// The store back in place of `refuse_as`. The store first: without both, its name would not resolve for a
    /// moment, which is a configuration error and no outage.
    pub async fn accept_again(&self, svc: &str, refuser: &str) -> Result<()> {
        self.start(svc).await?;
        docker(&["rm", "-f", refuser])?;
        Ok(())
    }

    pub(super) fn role(&self, name: &str) -> Result<Svc> {
        services(self.cx.st)?.into_iter().find(|s| s.name == name).ok_or_else(|| anyhow!("the stack has no service {name}"))
    }

    /// The settings of a role that `wrong` changes.
    pub(super) fn wrong_env(&self, svc: &Svc, wrong: &Wrong) -> Result<BTreeMap<String, Value>> {
        let es = self.event_store()?;
        let rs = self.read_store()?;
        let mut out = BTreeMap::new();
        for (k, v) in &svc.env {
            let mongo = v.starts_with("mongodb://") || k.contains("MONGO");
            let new = match wrong {
                Wrong::Host(h) => Some(swap_host(v, h, "no-such-store")).filter(|w| w != v),
                Wrong::ReadStoreLogin => mongo_login(v, "ct", WRONG_SECRET),
                Wrong::EventStoreLogin => match esdb_token(&es.command) {
                    Some(t) => v.contains(&t).then(|| v.replace(&t, WRONG_SECRET)),
                    None => {
                        let pw = es.env.get("POSTGRES_PASSWORD").cloned().unwrap_or_default();
                        if !mongo && k.ends_with("PASSWORD") && *v == pw {
                            Some(WRONG_SECRET.to_string())
                        } else {
                            url_password(v, &pw, WRONG_SECRET).filter(|_| !mongo)
                        }
                    }
                },
                Wrong::Database(to) => {
                    let db = es.env.get("POSTGRES_DB").cloned().unwrap_or_default();
                    let named = ["_DB", "_NAME", "_DATABASE"].iter().any(|s| k.ends_with(s)) && *v == db;
                    if mongo { None } else if named { Some(to.clone()) } else { url_database(v, &db, to) }
                }
            };
            if let Some(n) = new {
                out.insert(k.clone(), json!(n));
            }
        }
        if out.is_empty() {
            bail!("no variable of {} carries {wrong:?} (read store {})", svc.name, rs.name);
        }
        Ok(out)
    }

    /// Starts one more container of a role beside the running ones; a null unsets a variable.
    pub fn one_off(&self, role: &str, case: &str, env: &BTreeMap<String, Value>, run: &[&str]) -> Result<OneOff> {
        let n = self.next();
        let file = format!("compose.one{n}.yaml");
        std::fs::write(self.cx.st.compose_dir.join(&file), serde_yaml::to_string(&json!({ "services": { role: { "environment": env } } }))?)?;
        let name = format!("{}-one{n}", self.cx.st.project);
        let mut args = vec!["compose", "-p", &self.cx.st.project, "-f", "compose.bench.yaml", "-f", &file, "run", "-d", "--no-deps", "-T", "--name", &name];
        let (entry, rest) = run.split_first().map(|(a, b)| (Some(*a), b)).unwrap_or((None, &[]));
        if let Some(e) = entry {
            args.extend(["--entrypoint", e]);
        }
        args.push(role);
        args.extend(rest);
        let out = Command::new("docker").args(&args).env_remove("APP_ROLE").env_remove("DEV_CONSOLE").current_dir(&self.cx.st.compose_dir).output()?;
        if !out.status.success() {
            bail!("start a {role} container ({case}): {}", brief(&String::from_utf8_lossy(&out.stderr), 300));
        }
        Ok(OneOff { case: case.to_string(), role: role.to_string(), id: name })
    }

    /// Where a container of the role `api` answers: its own address in the network of the stack.
    pub fn base_of(&self, container: &str) -> Result<String> {
        let ip = inspect(container, "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}");
        let file = stack::read_compose(&self.cx.st.compose_dir)?;
        let port = file["services"]["api"]["ports"].as_sequence().and_then(|p| p.first()).and_then(stack::inner_port).ok_or_else(|| anyhow!("the api has no port in the compose file"))?;
        Ok(format!("http://{}:{port}", ip.split_whitespace().next().ok_or_else(|| anyhow!("{container} has no address"))?))
    }

    /// Waits until each container ended, reads exit code and log, and removes it.
    pub async fn ended(&self, all: Vec<OneOff>, secs: u64) -> Vec<(OneOff, Ended)> {
        let start = Instant::now();
        let mut exited: BTreeSet<String> = BTreeSet::new();
        while start.elapsed() < Duration::from_secs(secs) && exited.len() < all.len() {
            for o in &all {
                if !exited.contains(&o.id) && inspect(&o.id, "{{.State.Status}}") == "exited" {
                    exited.insert(o.id.clone());
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        all.into_iter()
            .map(|o| {
                let code = inspect(&o.id, "{{.State.ExitCode}}").parse().ok().filter(|_| exited.contains(&o.id));
                let log = plain(&docker(&["logs", &o.id]).unwrap_or_default());
                let _ = docker(&["rm", "-f", "-v", &o.id]);
                (o, Ended { code, log })
            })
            .collect()
    }

    pub(super) fn ops(&self, args: &[&str]) -> Ops {
        ops(&self.cx, args)
    }

    /// `ops` in a container of its own, for the time the worker is stopped.
    pub async fn ops_alone(&self, args: &[&str]) -> Result<(i64, Value, String)> {
        let mut run = vec!["ops"];
        run.extend(args);
        let o = self.one_off("worker", "ops", &BTreeMap::new(), &run)?;
        let (_, e) = self.ended(vec![o], 60).await.remove(0);
        let json = e.log.lines().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(Value::is_object)).or_else(|| serde_json::from_str(e.log.trim()).ok()).unwrap_or(Value::Null);
        Ok((e.code.unwrap_or(-1), json, e.log))
    }

    // ---- the outbound mock

    pub fn mock(&self, b: Behaviour) {
        if let Some(m) = self.cx.mock {
            let mut m = m.lock().unwrap();
            m.behaviour = b;
            m.hold = 0;
            m.answered = 0;
        }
    }

    pub fn hold_next(&self, n: usize) {
        if let Some(m) = self.cx.mock {
            m.lock().unwrap().hold = n;
        }
    }

    /// The outbound calls whose body holds `needle`.
    pub fn calls(&self, needle: &str) -> Vec<crate::mock::Call> {
        self.cx.mock.map(|m| m.lock().unwrap().calls.iter().filter(|c| c.body.contains(needle)).cloned().collect()).unwrap_or_default()
    }

    /// The outbound calls that reached `system`, whatever they carry.
    pub fn calls_to(&self, system: &str) -> Vec<crate::mock::Call> {
        self.cx.mock.map(|m| m.lock().unwrap().calls.iter().filter(|c| c.system == system).cloned().collect()).unwrap_or_default()
    }

    /// One fragment of the proposal and blueprint repository.
    pub fn family_file(&self, path: &str) -> Result<String> {
        let p = self.workspace.join("esdm-extensions").join(path);
        std::fs::read_to_string(&p).with_context(|| p.display().to_string())
    }
}

/// A log without its colours.
pub fn plain(log: &str) -> String {
    let mut out = String::with_capacity(log.len());
    let mut rest = log;
    while let Some((before, after)) = rest.split_once("\u{1b}[") {
        out.push_str(before);
        rest = after.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';');
        rest = rest.strip_prefix(|c: char| c.is_ascii_alphabetic()).unwrap_or(rest);
    }
    out + rest
}

/// Log lines that tell of a failure.
pub fn error_lines(log: &str) -> Vec<String> {
    let words = ["error", "exception", "traceback", "critical", "fatal", "panic"];
    log.lines().filter(|l| words.iter().any(|w| l.to_lowercase().contains(w))).map(|l| brief(l, 240)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_leave_a_log_and_its_text_stays() {
        assert_eq!(plain("\u{1b}[2mapp\u{1b}[0m \u{1b}[1;31mERROR\u{1b}[0m [x] m"), "app ERROR [x] m");
    }

    #[test]
    fn every_generators_event_table_is_read_and_written_and_another_one_is_an_error() {
        let of = |l: &str| Columns::of(&l.split(' ').map(String::from).collect::<Vec<_>>());
        for (names, row) in [
            ("id aggregate aggregate_id playhead event source correlation_id payload causation_id", json!({ "id": 7, "aggregate": "task", "aggregate_id": "a", "event": "todo.task.task-added", "source": "s", "payload": { "id": "a" }, "correlation_id": "c1" })),
            ("id subject playhead type source correlation_id payload", json!({ "id": 7, "subject": "/task/a", "type": "todo.task.task-added", "source": "s", "payload": { "id": "a" }, "correlation_id": "c1" })),
            ("id source subject type data playhead", json!({ "id": 7, "subject": "/task/a", "type": "todo.task.task-added", "source": "s", "data": { "payload": { "id": "a" }, "nimbusMeta": { "correlationid": "c1" } } })),
        ] {
            let c = of(names).unwrap();
            let e = from_pg(&c, &row).unwrap();
            assert_eq!((e.id.as_str(), e.subject.as_str(), e.ty.as_str(), e.payload["id"].as_str(), e.correlation.as_deref()), ("7", "/task/a", "todo.task.task-added", Some("a"), Some("c1")));
            let mut other = row.as_object().cloned().unwrap();
            c.put_subject(&mut other, "/task/b");
            assert_eq!(from_pg(&c, &Value::Object(other)).unwrap().subject, "/task/b");
        }
        for names in ["foo", "", "id subject source payload", "id aggregate event source payload"] {
            assert!(of(names).unwrap_err().to_string().contains("cannot read the table eventstore"));
        }
        assert!(from_pg(&of("id subject type source payload").unwrap(), &json!({ "id": 1, "subject": "", "type": "x" })).is_err());
    }

    #[test]
    fn a_refused_read_of_the_event_store_is_no_empty_store() {
        let line = json!({ "type": "event", "payload": { "id": "0", "subject": "/task/a", "type": "t", "data": {} } }).to_string();
        assert_eq!(esdb_events(200, &format!("{line}\n{line}\n")).unwrap().len(), 2);
        assert_eq!(esdb_events(200, "").unwrap().len(), 0);
        assert!(esdb_events(401, "unauthorized").is_err());
        assert!(esdb_events(200, "{\"type\":\"error\",\"payload\":{\"error\":\"x\"}}").is_err());
        assert!(esdb_events(200, &line[..20]).is_err());
    }

    #[test]
    fn a_login_or_database_changes_in_a_url_and_nothing_else() {
        assert_eq!(url_password("postgres://app:app@eventstore:5432/app", "app", "x"), Some("postgres://app:x@eventstore:5432/app".into()));
        assert_eq!(url_password("app", "app", "x"), None);
        assert_eq!(url_database("jdbc:postgresql://eventstore:5432/app", "app", "y"), Some("jdbc:postgresql://eventstore:5432/y".into()));
        assert_eq!(url_database("mongodb://readstore:27017/app", "app", "y"), None);
        assert_eq!(mongo_login("mongodb://readstore:27017", "u", "p"), Some("mongodb://u:p@readstore:27017/?authSource=admin".into()));
        assert_eq!(mongo_login("mongodb://readstore:27017/app?w=1", "u", "p"), Some("mongodb://u:p@readstore:27017/app?w=1&authSource=admin".into()));
        assert_eq!(mongo_login("app", "u", "p"), None);
    }

    #[test]
    fn a_payload_is_found_with_and_without_an_envelope() {
        let bare = json!({ "id": "a", "payload": "text", "x": 1 });
        assert_eq!(inner_payload(&bare), bare);
        let wrapped_one = json!({ "payload": { "id": "a" }, "nimbusMeta": {} });
        assert_eq!(inner_payload(&wrapped_one), json!({ "id": "a" }));
        assert_eq!(wrapped(&wrapped_one, &json!({ "id": 1 })), json!({ "payload": { "id": 1 }, "nimbusMeta": {} }));
    }
}
