//! An app in production: large and broken bodies, stops, its secrets, lost stores and a second worker (blueprint R11).

use super::super::fault_proxy::{Mode, Wire};
use super::super::round6::worker_through_proxy;
use super::super::*;
use super::lab::{plain, Ans, Found, Lab, StoredEvent};
use super::process::LONG_AGO;
use super::raw::{self, Framing};
use crate::client::hmac_hex;

const MIB: usize = 1_048_576;
const CREATE: &str = "listing/list-company";
const ROWS: &str = "listing/find-companies";

/// The answer while a store is away: nothing about which one, where it is or what its driver said.
pub fn unavailable() -> Value {
    json!({ "error": "SERVICE_UNAVAILABLE", "message": "A store gave no answer in time", "details": { "errorCode": "STORE_UNAVAILABLE" } })
}

// ---------------------------------------------------------------- the request

// blueprint-test: R11-20.body-above-the-limit-is-413
pub async fn body_limit(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    let t = lab.tag();
    let body = |id: &str, size: usize| {
        let mut b = json!({ "id": format!("{id}{t}"), "name": "Firma", "email": "gross@example.org" }).to_string().into_bytes();
        b.resize(size, b' ');
        b
    };
    let send = async |path: &str, b: Vec<u8>, framing: Framing| raw::post(lab.cx.base, path, &[], &b, framing, Duration::from_secs(60)).await;
    for (what, id, framing) in [("with a Content-Length", "a", Framing::Length), ("chunked", "b", Framing::Chunked)] {
        let a = send(CREATE, body(id, MIB), framing).await;
        f.want(a.status == 200, &format!("a body of 1048576 bytes, {what}"), "200", a.show());
    }
    let want = json!({ "error": "BODY_TOO_LARGE", "message": "The request body has more than 1048576 bytes", "details": { "errorCode": "BODY_TOO_LARGE" } });
    for (what, path, size, framing) in [
        ("1048577 bytes with a Content-Length", CREATE, MIB + 1, Framing::Length),
        ("1048577 bytes, chunked", CREATE, MIB + 1, Framing::Chunked),
        ("17 MiB", CREATE, 17 * MIB, Framing::Length),
        ("1048577 bytes to the webhook without a signature", "hooks/psp/payment-settled", MIB + 1, Framing::Length),
    ] {
        let a = send(path, body("c", size), framing).await;
        f.want(a.status == 413 && a.body == want, &format!("a body of {what}"), &format!("413 {want}"), a.show());
    }
    let h = lab.health().await;
    f.want(h.status == 200 && h.body["status"]["httpApi"] == "OK", "/health afterwards", "200 with httpApi OK", h.show());
    let stored: Vec<StoredEvent> = lab.events().await?.into_iter().skip(before).collect();
    f.same("stored events", BTreeSet::from([format!("a{t}"), format!("b{t}")]), stored.iter().map(|e| e.payload["id"].as_str().unwrap_or("").to_string()).collect());
    f.same("their number", 2, stored.len());
    f.done()
}

// blueprint-test: R11-36.body-that-is-no-utf-8-is-400
pub async fn no_utf8(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    let send = async |name: &[u8]| {
        let body = [format!("{{\"id\":\"u{}\",\"name\":\"", lab.tag()).as_bytes(), name, b"\",\"email\":\"u@example.org\"}"].concat();
        raw::post(lab.cx.base, CREATE, &[], &body, Framing::Length, Duration::from_secs(30)).await
    };
    for bytes in [&b"\xff"[..], b"\xc3", b"\xc0\xaf", b"\xed\xa0\x80", b"\xf4\x90\x80\x80"] {
        f.refusal(&format!("a name of the bytes {bytes:02x?}"), &send(bytes).await, 400, "INVALID_INPUT", "INVALID_BODY");
    }
    let a = send("ä".as_bytes()).await;
    f.want(a.status == 200, "a name of the bytes c3 a4", "200", a.show());
    let names: Vec<String> = lab.events().await?.iter().skip(before).map(|e| e.payload["name"].as_str().unwrap_or("").to_string()).collect();
    f.same("names in the stored events", vec!["ä".to_string()], names);
    f.done()
}

// blueprint-test: R11-37.correlation-header-counts-when-it-is-plain
pub async fn correlation_header(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let (most, more) = ("c".repeat(200), "c".repeat(201));
    let ulid = |s: &str| s.len() == 26 && s.chars().all(|c| c.is_ascii_digit() || (c.is_ascii_uppercase() && !"ILOU".contains(c)));
    for (what, headers, want) in [
        ("200 letters", vec![("x-correlation-id", most.as_bytes())], Some(most.as_str())),
        ("201 letters", vec![("x-correlation-id", more.as_bytes())], None),
        ("an empty one and x-request-id: second", vec![("x-correlation-id", &b""[..]), ("x-request-id", b"second")], Some("second")),
        ("`two words` and request-id: third", vec![("x-correlation-id", b"two words"), ("request-id", b"third")], Some("third")),
        ("`café`", vec![("x-correlation-id", "café".as_bytes())], None),
        ("no header", vec![], None),
    ] {
        let id = format!("k{}", lab.tag());
        let a = raw::post(lab.cx.base, CREATE, &headers, json!({ "id": id, "name": "Firma", "email": "k@example.org" }).to_string().as_bytes(), Framing::Length, Duration::from_secs(30)).await;
        if !f.setup(&format!("list-company with {what}"), &a) {
            continue;
        }
        let given = a.headers.get("x-correlation-id").cloned().unwrap_or_default();
        let stored = lab.events_of("listed", &id).await?.first().and_then(|e| e.correlation.clone()).unwrap_or_default();
        let good = given == stored && want.map_or(ulid(&given), |w| given == w);
        f.want(good, &format!("x-correlation-id of the answer and the stored event with {what}"), want.unwrap_or("one new ULID in both"), format!("`{given}` and `{stored}`"));
    }
    f.done()
}

// blueprint-test: R11-34.longer-id-of-before-still-works
pub async fn longer_id(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(reader) = super::runtime::active_reader(lab, &mut f).await else { return f.done() };
    let Some(fine) = super::runtime::charge(lab, &mut f, &reader).await else { return f.done() };
    let Some(like) = lab.events_of("fine-charged", &fine).await?.into_iter().next() else { bail!("charge-fine stored no event") };
    let t = lab.tag();
    let id = format!("{t}{}", "o".repeat(300 - t.len()));
    let mut payload = like.payload.clone();
    payload["id"] = json!(id);
    lab.plant_event(&like, &id, payload).await?;
    let a = lab.post("fines/pay-fine", json!({ "id": id, "paidOn": "2026-01-01" })).await;
    f.want(a.status == 200, "pay-fine of a stored fine whose id has 300 letters", "200", a.show());
    let stored: Vec<StoredEvent> = lab.events().await?.into_iter().filter(|e| e.of(&id)).collect();
    f.same("its events", vec!["fine-charged", "fine-paid"], stored.iter().map(|e| e.ty.rsplit('.').next().unwrap_or("")).collect());
    f.same("subjects of its events", 1, stored.iter().map(|e| &e.subject).collect::<BTreeSet<_>>().len());
    f.done()
}

// ---------------------------------------------------------------- stop and start

// blueprint-test: R11-22.stop-ends-at-its-deadline
pub async fn stop_deadline(lab: &Lab<'_>) -> Result<Outcome> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    lab.shared().await?;
    let mut f = Found::default();
    let mut seen = Vec::new();
    // A busy machine may hold up one end, not three.
    while seen.len() < 3 && seen.iter().all(|(code, secs)| *code == 0 && *secs > 9.8) {
        let api = lab.c("api")?;
        // Straight to the container: the proxy of a published port would hold the connection as well.
        let mut open = tokio::net::TcpStream::connect(raw::address(&lab.base_of(&api)?)).await?;
        open.write_all(&[raw::head(CREATE, &[], "content-length: 50"), b"{".to_vec()].concat()).await?;
        let early = tokio::time::timeout(Duration::from_secs(2), open.read(&mut [0u8; 64])).await;
        f.want(early.is_err(), "setup: a POST whose body has not come yet", "no answer", format!("{early:?}"));
        seen.push(lab.end(&api).await?);
        drop(open);
        lab.start("api").await?;
        lab.ready().await?;
    }
    let good = seen.iter().all(|(code, secs)| *code == 0 && *secs >= 7.5) && seen.iter().any(|(_, secs)| *secs <= 9.8);
    let shown: Vec<String> = seen.iter().map(|(code, secs)| format!("exit {code} after {secs:.1} s")).collect();
    f.want(good, "the api on SIGTERM while one request is open", "exit 0 after 7.5 to 9.8 s", shown.join(", "));
    f.done()
}

// blueprint-test: R11-27.third-failure-at-boot-ends-the-process
pub async fn third_boot_failure(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    lab.stores_only().await?;
    lab.js("d.createCollection('derived_fields', {validator: {never: 1}}); print('{}')")?;
    let o = lab.one_off("worker", "a read store that refuses every write into derived_fields", &BTreeMap::new(), &[])?;
    let (o, e) = lab.ended(vec![o], 180).await.remove(0);
    f.same(&format!("exit code of the worker with {}", o.case), Some(1), e.code);
    f.want(e.log.contains("Document failed validation"), "its log", "`Document failed validation`", e.log.lines().rev().take(6).collect::<Vec<_>>().join(" / "));
    f.done()
}

// blueprint-test: R11-23.compose-needs-its-secret
pub async fn needs_its_secret(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let project = format!("{}-secret", lab.cx.st.project);
    let dir = &lab.cx.st.compose_dir;
    let seen = secret_cases(lab, &mut f, &project).await;
    // Whatever was started has to go, and the file needs some value to be read at all.
    let name = secret_name(lab)?;
    let gone = Command::new("docker").args(["compose", "-p", &project, "-f", "compose.yaml", "down", "-v", "--remove-orphans"]).env(&name, "x").current_dir(dir).output()?;
    if !gone.status.success() {
        bail!("remove {project}: {}", brief(&String::from_utf8_lossy(&gone.stderr), 300));
    }
    seen?;
    f.done()
}

/// The variable of the event store's secret: stated for EventSourcingDB, the generator's own name for PostgreSQL.
fn secret_name(lab: &Lab<'_>) -> Result<String> {
    if !lab.is_pg() {
        return Ok("ESDB_API_TOKEN".into());
    }
    let file: serde_yaml::Value = serde_yaml::from_slice(&std::fs::read(lab.cx.st.compose_dir.join("compose.yaml"))?)?;
    let named = file["secrets"].as_mapping().into_iter().flatten().find_map(|(_, s)| s["environment"].as_str().map(String::from));
    let password = file["services"][lab.event_store()?.name.as_str()]["environment"]["POSTGRES_PASSWORD"].as_str().unwrap_or("").to_string();
    let referred = password.strip_prefix("${").map(|p| p.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>());
    named.or(referred).filter(|n| !n.is_empty()).ok_or_else(|| anyhow!("compose.yaml names no variable for the password of the event store: `{password}`"))
}

/// `service -> [address:port inside]`, as compose reads the files.
fn published(services: &Value) -> BTreeMap<String, Vec<String>> {
    let host = |p: &Value| p["host_ip"].as_str().unwrap_or("*").to_string();
    services.as_object().into_iter().flatten().map(|(n, s)| (n.clone(), s["ports"].as_array().into_iter().flatten().map(|p| format!("{}:{}", host(p), p["target"])).collect())).collect()
}

async fn secret_cases(lab: &Lab<'_>, f: &mut Found, project: &str) -> Result<()> {
    let (name, es) = (secret_name(lab)?, lab.event_store()?.name);
    let secret = format!("geheim-{}-0123456789-0123456789-0123456789", lab.tag());
    let compose = |deployed: bool, value: Option<&str>, args: &[&str]| -> Result<(bool, String, String)> {
        let mut c = Command::new("docker");
        c.args(["compose", "-p", project]).args(if deployed { &["-f", "compose.yaml"][..] } else { &[] }).args(args).current_dir(&lab.cx.st.compose_dir);
        for k in [name.as_str(), "ESDB_API_TOKEN", "POSTGRES_PASSWORD", "COMPOSE_FILE"] {
            c.env_remove(k);
        }
        if let Some(v) = value {
            c.env(&name, v);
        }
        let o = c.output()?;
        Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string()))
    };
    let up = ["up", "-d", "--wait", "--wait-timeout", "240", &es];
    let (ok, _, err) = compose(true, None, &up)?;
    f.want(!ok && err.contains(&name), &format!("compose.yaml alone without {name}"), "does not start and names the variable", if ok { "it started".into() } else { brief(&err, 300) });
    let (ok, _, _) = compose(true, Some(""), &["up", "-d", "--wait", "--wait-timeout", "25", &es])?;
    f.want(!ok, &format!("compose.yaml alone with an empty {name}"), "the store does not start", "it is healthy");
    let (ok, _, err) = compose(true, Some(&secret), &up)?;
    f.want(ok, &format!("compose.yaml alone with {name}"), "a healthy event store", brief(&err, 300));
    for (what, deployed, value) in [("compose.yaml", true, Some(secret.as_str())), ("both files", false, None)] {
        let (ok, out, err) = compose(deployed, value, &["config", "--format", "json"])?;
        if !ok {
            f.want(false, &format!("`docker compose config` of {what}"), "exit 0", brief(&err, 300));
            continue;
        }
        let services = serde_json::from_str::<Value>(&out)?["services"].clone();
        let ports = published(&services);
        let open: Vec<&String> = ports.iter().filter(|(_, p)| !p.is_empty()).map(|(n, _)| n).collect();
        if deployed {
            f.want(open == ["api"] && ports["api"].len() == 1, &format!("ports that {what} publishes"), "one, of the api", format!("{ports:?}"));
        } else {
            let mut want = vec![es.clone(), lab.read_store()?.name, "api".to_string()];
            want.sort();
            f.want(open.iter().map(|o| o.to_string()).collect::<Vec<_>>() == want && ports.values().flatten().all(|p| p.starts_with("127.0.0.1:")), &format!("ports of {what}"), "the stores and the api, each on 127.0.0.1 only", format!("{ports:?}"));
        }
        // The secret the store itself has: given, or the local one.
        let store = &services[es.as_str()];
        let has = match value {
            Some(v) => v.to_string(),
            None if lab.is_pg() => store["environment"]["POSTGRES_PASSWORD"].as_str().unwrap_or("").to_string(),
            None => esdb_token(&store["command"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).unwrap_or_default(),
        };
        for role in ROLES {
            f.want(!has.is_empty() && services[role]["environment"].to_string().contains(&has), &format!("the environment of {role} in {what}"), "the secret of the event store", "another one or none");
        }
    }
    let text = std::fs::read_to_string(lab.cx.st.compose_dir.join("compose.yaml"))?;
    f.want(lab.is_pg() || !text.contains("--api-token=d"), "compose.yaml", "no token", "a token");
    Ok(())
}

// ---------------------------------------------------------------- the read store

fn company(name: &str) -> Value {
    json!({ "slug": name.to_lowercase(), "name": name, "city": "Isenrath", "district": "ML", "branchCodes": ["28.41"], "branchTitles": ["Getriebe"], "description": "Wellen", "lat": 51.0, "lng": -13.0, "listedOn": "2026-03-01" })
}

// blueprint-test: R11-25.page-of-large-rows-answers
pub async fn large_rows(lab: &Lab<'_>) -> Result<Outcome> {
    const SIZE: usize = 4 * MIB;
    lab.fresh().await?;
    let mut f = Found::default();
    for part in [0..5, 5..28] {
        let mut ids = Vec::new();
        for n in part.clone() {
            let a = lab.post(CREATE, company(&format!("Firma{n:03}"))).await;
            if !f.setup("list-company", &a) {
                return f.done();
            }
            ids.push(a.id());
        }
        let n = part.end;
        if lab.until(60, async || (lab.get(&format!("{ROWS}?pageSize=1")).await.body["total"] == n).then_some(())).await.is_none() {
            f.want(false, "setup: find-companies", &format!("total {n} within 60 s"), lab.get(&format!("{ROWS}?pageSize=1")).await.show());
            return f.done();
        }
        // The stored rows are made large: every other field stays as the app wrote it.
        lab.js(&format!("const x = 'x'.repeat({SIZE}); for (const r of d.rm_companies.find({{}}, {{_id: 1}}).toArray()) d.rm_companies.updateOne({{_id: r._id}}, {{$set: {{description: x}}}}); print('{{}}')"))?;
        for (query, want) in [("?pageSize=50", Some((0..n).collect::<Vec<_>>())), ("?pageSize=50&near=51,7&sort=distance", None), ("?pageSize=2&page=2", Some(vec![2, 3]))] {
            let a = lab.request("GET", &format!("{ROWS}{query}"), &[], None, Duration::from_secs(180)).await;
            let items = a.items();
            let names: Vec<usize> = items.iter().filter_map(|r| r["name"].as_str()?.strip_prefix("Firma")?.parse().ok()).collect();
            let whole = items.iter().all(|r| r["description"].as_str().is_some_and(|d| d.len() == SIZE));
            let rows = want.as_ref().map_or(names.len() == n, |w| *w == names);
            let saw = if a.status == 200 { format!("200, total {}, rows {names:?}, {}", a.body["total"], if whole { "whole" } else { "not whole" }) } else { a.show() };
            f.want(a.status == 200 && a.body["total"] == n && rows && whole, &format!("find-companies{query} with {n} rows of 4 MiB"), &format!("200, total {n}, rows {}, whole", want.map_or("in any order".into(), |w| format!("{w:?}"))), saw);
        }
    }
    f.done()
}

// blueprint-test: R11-28.silent-worker-is-degraded
pub async fn silent_worker(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let beat = |ms: i64| lab.js(&format!("const at = new Date(Date.now() - {ms}); d.heartbeats.updateOne({{_id: 'worker'}}, {{$set: {{at}}}}, {{upsert: true}}); print(JSON.stringify({{at: at.toISOString()}}))"));
    lab.stop("worker")?;
    lab.js("d.heartbeats.deleteMany({}); print('{}')")?;
    // Without a heartbeat the start of the asked process counts.
    lab.stop("api")?;
    lab.start("api").await?;
    for (what, age) in [("no heartbeat", None), ("one of 40 s ago", Some(40_000)), ("one of 70 s ago", Some(70_000))] {
        let at = match age {
            Some(ms) => beat(ms)?["at"].clone(),
            None => Value::Null,
        };
        let (h, silent) = (lab.health().await, age == Some(70_000));
        f.same(&format!("{what}: status of /health"), 200, h.status);
        f.eq(&format!("{what}: status.worker"), json!(if silent { "DEGRADED" } else { "OK" }), &h.body["status"]["worker"]);
        f.eq(&format!("{what}: status.subscriptions"), json!("OK"), &h.body["status"]["subscriptions"]);
        f.eq(&format!("{what}: degraded"), if silent { json!([{ "id": "worker", "since": at, "error": "no heartbeat for 60 s" }]) } else { json!([]) }, &h.body["degraded"]);
    }
    let at = beat(70_000)?["at"].clone();
    let (code, o, log) = lab.ops_alone(&["status"]).await?;
    f.want(code == 1 && o["status"]["worker"] == "DEGRADED" && o["degraded"][0]["id"] == "worker" && o["degraded"][0]["since"] == at, "`ops status` with one of 70 s ago", "exit 1, status.worker DEGRADED and the worker first in degraded", format!("exit {code}: {}", brief(&log, 400)));
    lab.start("worker").await?;
    let ok = lab.until(90, async || Some(lab.health().await).filter(|h| h.body["status"]["worker"] == "OK" && h.body["degraded"] == json!([]))).await;
    f.want(ok.is_some(), "/health once a worker runs", "status.worker OK and nothing degraded within 90 s", lab.health().await.show());
    f.done()
}

/// The search stack whose read store refuses connections, judged by two ids.
async fn without_read_store(lab: &Lab<'_>) -> Result<Value> {
    if let Some(v) = lab.recall("without a read store") {
        return Ok(v);
    }
    lab.shared().await?;
    let rs = lab.read_store()?.name;
    let deny = lab.refuse_as(&rs);
    lab.stop(&rs)?;
    let deny = deny?;
    let since = now_stamp();
    let ask = async |path: &str| {
        let a = lab.request("GET", path, &[], None, Duration::from_secs(90)).await;
        json!({ "status": a.status, "body": a.body, "raw": brief(&a.raw, 400), "secs": a.secs })
    };
    ask(ROWS).await;
    let mut v = json!({ "query": ask(ROWS).await, "subscriptions": ask("health/subscriptions").await });
    let log = plain(&logs_since(&lab.c("api")?, &since));
    lab.accept_again(&rs, &deny).await?;
    lab.all_running(120).await;
    v["named"] = json!(log.contains(":27017") || (log.contains(&rs) && log.contains("27017")));
    let told: Vec<&str> = log.lines().filter(|l| !l.contains(" INFO ")).collect();
    v["log"] = json!(brief(&told.join(" / "), 900));
    Ok(lab.record("without a read store", v))
}

// blueprint-test: R11-31.lost-read-store-answers-503-in-5-s
pub async fn lost_read_store(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let v = without_read_store(lab).await?;
    let q = &v["query"];
    let secs = q["secs"].as_f64().unwrap_or(99.0);
    f.want(q["status"] == 503 && q["body"]["details"]["errorCode"] == "STORE_UNAVAILABLE" && secs <= 10.0, "the second find-companies without a read store", "503 STORE_UNAVAILABLE within 10 s (READ_STORE_DEADLINE_MS is 5 s)", format!("{} {} after {secs:.1} s", q["status"], q["raw"]));
    f.note(format!("after {secs:.1} s"));
    f.done()
}

// blueprint-test: R11-33.answers-name-no-host
pub async fn no_host(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let v = without_read_store(lab).await?;
    for (what, a) in [("find-companies", &v["query"]), ("/health/subscriptions", &v["subscriptions"])] {
        f.want(a["status"] == 503 && a["body"] == unavailable(), &format!("{what} without a read store"), &format!("503 {}", unavailable()), format!("{} {}", a["status"], a["raw"]));
    }
    f.want(v["named"] == true, "the log of the api", "host and port of the read store", &v["log"]);
    f.done()
}

// ---------------------------------------------------------------- the event store

// blueprint-test: R11-4.event-store-of-another-moment-ends-the-boot
pub async fn other_event_store(lab: &Lab<'_>) -> Result<Outcome> {
    const TEXT: &str = "the event store is not the one this read store has read";
    lab.shared().await?;
    let mut f = Found::default();
    let mut at = 0;
    for _ in 0..3 {
        let Some(r) = super::runtime::active_reader(lab, &mut f).await else { return f.done() };
        at = lab.wait_events("card-issued", &r, 1, 60).await?.first().map_or(at, StoredEvent::position);
    }
    let events = lab.events().await?;
    let Some(last) = events.iter().map(StoredEvent::position).max() else { bail!("no event is stored") };
    lab.until(60, async || lab.cursor("readers_1").ok().flatten().filter(|p| *p >= at)).await;
    lab.stop("worker")?;
    let good = lab.doc("subscriptions", "readers_1")?;
    let mut cases = vec![(format!("the cursor {} above the newest event {last}", last + 90), json!({ "position": last + 90 }))];
    cases.push((format!("another hash of the event {last}"), json!({ "position": last, "last": { "id": last.to_string(), "hash": "f".repeat(64) } })));
    for (case, change) in cases {
        lab.js(&format!("d.subscriptions.updateOne({{_id: 'readers_1'}}, {{$set: {change}}}); print('{{}}')"))?;
        let o = lab.one_off("worker", &case, &BTreeMap::new(), &[])?;
        let (_, e) = lab.ended(vec![o], 120).await.remove(0);
        f.same(&format!("exit code of the worker with {case}"), Some(78), e.code);
        f.want(e.log.contains(TEXT), &format!("its log with {case}"), &format!("`{TEXT}`"), e.log.lines().rev().take(4).collect::<Vec<_>>().join(" / "));
    }
    lab.js(&format!("d.subscriptions.replaceOne({{_id: 'readers_1'}}, EJSON.parse({})); print('{{}}')", json!(good.to_string())))?;
    lab.start("worker").await?;
    let l = lab.all_running(90).await;
    f.want(!l.is_empty() && l.iter().all(|e| e["state"] == "running"), "the subscriptions with the right cursor again", "all running", json!(l));
    f.done()
}

// blueprint-test: R11-5.silent-connections-are-replaced
pub async fn silent_connections(lab: &Lab<'_>) -> Result<Outcome> {
    const ROUNDS: usize = 4;
    lab.shared().await?;
    let mut f = Found::default();
    let pg = pg_of(lab.cx.st)?.ok_or_else(|| anyhow!("no PostgreSQL service"))?;
    lab.spoiled();
    let (proxy, _) = worker_through_proxy(&lab.cx, &pg.svc, 5432, Wire::Postgres, 1).await?;
    lab.ready().await?;
    let add = async |title: &str| lab.post("tasks/add-task", json!({ "title": title })).await;
    let first = add("vorher").await;
    f.setup("add-task", &first);
    if lab.row("tasks/list-tasks", &first.id(), 60).await.is_none() {
        f.want(false, "setup: a task through the proxy", "its row within 60 s", "none");
        return f.done();
    }
    let (mut took, mut before) = (Vec::new(), 0);
    // Each round takes the open connections away again: an app that keeps the silent ones has none left after a few.
    for round in 1..=ROUNDS {
        proxy.set(Mode::SilenceOpen);
        let all = lab.until(60, async || Some(proxy.counts.silenced.load(Ordering::Relaxed)).filter(|n| *n > before)).await;
        let Some(all) = all else {
            f.want(false, &format!("setup: round {round}: open connections that pass no byte any more"), "at least one", 0);
            break;
        };
        before = all;
        let (task, start, mut halted) = (add(&format!("danach {round}")).await, Instant::now(), None);
        f.setup("add-task", &task);
        let mut shown = false;
        while !shown && start.elapsed() < Duration::from_secs(90) {
            halted = halted.or(lab.subs().await.into_iter().find(|e| e["state"] == "halted"));
            shown = lab.row("tasks/list-tasks", &task.id(), 1).await.is_some();
        }
        took.push(format!("{:.1}", start.elapsed().as_secs_f64()));
        f.want(shown, &format!("round {round}: the row of a task stored while the open connections are silent"), "there within 90 s (the rule is 20 s on a free machine)", "none");
        f.want(halted.is_none(), "the subscriptions meanwhile", "none is halted", halted.unwrap_or(Value::Null));
        if !shown {
            break;
        }
    }
    f.note(format!("{before} connections were silent in all; seconds until each row: {}", took.join(", ")));
    f.done()
}

// blueprint-test: R11-8.other-isolation-default-of-the-database
pub async fn isolation_default(lab: &Lab<'_>) -> Result<Outcome> {
    lab.fresh().await?;
    let mut f = Found::default();
    let db = pg_of(lab.cx.st)?.ok_or_else(|| anyhow!("no PostgreSQL service"))?.db;
    lab.sql(&format!("ALTER DATABASE \"{db}\" SET default_transaction_isolation TO 'repeatable read'"))?;
    lab.restart(&ROLES).await?;
    let set = lab.sql("SHOW default_transaction_isolation")?;
    f.same("setup: the default of a new connection", "repeatable read".to_string(), set.trim().to_string());
    let o = lab.one_off("api", "a second api", &BTreeMap::new(), &[])?;
    let seen = two_writers(lab, &mut f, &o.id).await;
    let _ = docker(&["rm", "-f", "-v", &o.id]);
    seen?;
    let v = lab.ops(&["verify"]);
    f.want(v.code == 0, "`ops verify`", "exit 0", format!("exit {}: {}", v.code, v.text));
    f.done()
}

async fn two_writers(lab: &Lab<'_>, f: &mut Found, second: &str) -> Result<()> {
    const ROUNDS: usize = 150;
    let bases = [lab.cx.base.to_string(), lab.base_of(second)?];
    stack::wait_ready(&lab.cx.api.client, &bases[1], Duration::from_secs(180)).await?;
    let t = lab.tag();
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let mut tasks = Vec::new();
    for (n, base) in bases.into_iter().enumerate() {
        let (gate, client, t) = (gate.clone(), lab.cx.api.client.clone(), t.clone());
        tasks.push(tokio::spawn(async move {
            let create = async |id: String| Ans::of(client.post(format!("{base}/{CREATE}")).timeout(Duration::from_secs(60)).header("content-type", "application/json").body(json!({ "id": id, "name": "Firma", "email": "i@example.org" }).to_string())).await;
            let (mut own, mut shared) = (Vec::new(), Vec::new());
            for i in 0..ROUNDS {
                gate.wait().await;
                own.push(create(format!("own{n}-{t}-{i}")).await);
                shared.push(create(format!("both-{t}-{i}")).await);
            }
            (own, shared)
        }));
    }
    let (mut own, mut shared) = (Vec::new(), Vec::new());
    for t in tasks {
        let (o, s) = t.await?;
        own.extend(o);
        shared.extend(s);
    }
    let bad = |l: &[Ans]| l.iter().filter(|a| !a.ok() && a.code() != "SUBJECT_NOT_PRISTINE").map(Ans::show).collect::<BTreeSet<_>>().into_iter().take(3).collect::<Vec<_>>().join("; ");
    f.same("creates of an id of its own that answer 200", 2 * ROUNDS, own.iter().filter(|a| a.ok()).count());
    f.same("creates of an id that both use that answer 200", ROUNDS, shared.iter().filter(|a| a.ok()).count());
    f.want(bad(&own).is_empty() && bad(&shared).is_empty(), "the others", "409 SUBJECT_NOT_PRISTINE", format!("{} {}", bad(&own), bad(&shared)));
    let stored = lab.events().await?.iter().filter(|e| e.payload["id"].as_str().is_some_and(|i| i.starts_with(&format!("both-{t}-")))).count();
    f.same("events on the subjects that both use", ROUNDS, stored);
    Ok(())
}

// ---------------------------------------------------------------- two workers

// blueprint-test: R11-14.two-workers-take-effect-once
pub async fn two_workers(lab: &Lab<'_>) -> Result<Outcome> {
    const LOANS: usize = 40;
    lab.fresh().await?;
    let mut f = Found::default();
    stack::compose(lab.cx.st, &["up", "-d", "--no-deps", "--no-recreate", "--scale", "worker=2", "worker"], false)?;
    let workers = || -> Result<Vec<String>> { Ok(stack::compose(lab.cx.st, &["ps", "-q", "worker"], false)?.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_hexdigit())).collect()) };
    let up = lab.until(180, async || workers().ok().filter(|l| l.len() == 2 && l.iter().all(|c| inspect(c, "{{.State.Health.Status}}") == "healthy"))).await;
    f.want(up.is_some(), "setup: two workers", "both healthy within 180 s", format!("{:?}", workers()?));
    let t = lab.tag();
    let body = |i: usize| json!({ "copyId": format!("copy-{t}-{i}"), "readerId": format!("reader-{t}-{i}"), "email": format!("{t}x{i}x@example.org"), "title": format!("Titel {i}"), "dueAt": "2020-01-08T00:00:00.000Z", "remindAt": LONG_AGO });
    let opened = lab.at_once((0..LOANS).map(|i| ("circulation/open-loan".to_string(), body(i))).collect()).await;
    if let Some(a) = opened.iter().find(|a| !a.ok()) {
        f.setup("open-loan", a);
        return f.done();
    }
    let loans: BTreeSet<String> = opened.iter().map(Ans::id).collect();
    const EVENTS: [&str; 3] = ["borrower-reminded", "loan-overdue", "fine-charged"];
    let all = async || -> Result<BTreeMap<&str, Vec<String>>> {
        let l = lab.events().await?;
        Ok(EVENTS.iter().map(|n| (*n, l.iter().filter(|e| e.is(n)).map(|e| e.payload["loanId"].as_str().or(e.payload["id"].as_str()).unwrap_or("").to_string()).filter(|i| loans.contains(i)).collect())).collect())
    };
    let keys = || -> (usize, BTreeSet<String>) {
        let l: Vec<_> = lab.calls(&t).into_iter().filter(|c| c.system == "mailer").collect();
        (l.len(), l.iter().filter_map(|c| c.headers.get("idempotency-key").cloned()).collect())
    };
    lab.until(240, async || all().await.ok().filter(|m| m.values().all(|l| l.len() >= LOANS) && keys().1.len() >= LOANS)).await;
    // A second effect of the other worker would follow within its next ticks and the pause after a failure.
    let last = lab.events().await?.iter().map(StoredEvent::position).max().unwrap_or(0);
    let pm = lab.until(60, async || lab.cursor("pm_loan_watch_1").ok().flatten().filter(|p| *p >= last)).await;
    f.want(pm.is_some() || !lab.is_pg(), "the cursor of the process manager", "at the newest event within 60 s", format!("{:?}, the newest is {last}", lab.cursor("pm_loan_watch_1")?));
    tokio::time::sleep(Duration::from_secs(5)).await;
    for (name, l) in all().await? {
        f.want(l.len() == LOANS && l.iter().collect::<BTreeSet<_>>().len() == LOANS, &format!("{name} events"), &format!("one for each of the {LOANS} loans"), format!("{} for {} loans", l.len(), l.iter().collect::<BTreeSet<_>>().len()));
    }
    let (calls, different) = keys();
    f.want(different.len() == LOANS && calls <= 2 * LOANS, "mails", &format!("{LOANS} different Idempotency-Keys in at most {} calls", 2 * LOANS), format!("{} keys in {calls} calls", different.len()));
    let h = lab.health().await;
    f.want(h.body["haltedSubscriptions"] == json!([]) && h.body["haltedProcesses"] == json!([]), "/health", "nothing halted", h.show());
    f.done()
}

// ---------------------------------------------------------------- bodies and events no app takes

fn too_large() -> Value {
    json!({ "error": "BODY_TOO_LARGE", "message": "An event of this command is larger than the event store accepts", "details": { "errorCode": "BODY_TOO_LARGE" } })
}

fn gzip(plain: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new("gzip").arg("-c").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().context("gzip")?;
    let (mut stdin, plain) = (child.stdin.take().ok_or_else(|| anyhow!("gzip has no input"))?, plain.to_vec());
    let feed = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &plain));
    let out = child.wait_with_output()?;
    feed.join().map_err(|_| anyhow!("gzip took no input"))??;
    Ok(out.stdout)
}

// blueprint-test: R11-36.marked-or-encoded-body-is-400
pub async fn marked_or_encoded(lab: &Lab<'_>) -> Result<Outcome> {
    const HOOK: &str = "hooks/psp/payment-settled";
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    let t = lab.tag();
    let company = |id: &str| json!({ "id": format!("{id}{t}"), "name": "Firma", "email": "m@example.org" }).to_string().into_bytes();
    let marked = |b: Vec<u8>| [&b"\xef\xbb\xbf"[..], &b].concat();
    let paid = json!({ "paymentId": format!("p{t}"), "amount": 200 }).to_string().into_bytes();
    for (what, path, body, encoding) in [
        ("a byte order mark", CREATE, marked(company("a")), None),
        ("a packed body with Content-Encoding: gzip", CREATE, gzip(&company("b"))?, Some("gzip")),
        ("a plain body with Content-Encoding: gzip", CREATE, company("c"), Some("gzip")),
        ("50 MiB of blanks, packed, with Content-Encoding: gzip", CREATE, gzip(&vec![b' '; 50 * MIB])?, Some("gzip")),
        ("a byte order mark, to the webhook, signed", HOOK, marked(paid.clone()), None),
        ("a packed body with Content-Encoding: gzip, to the webhook, signed", HOOK, gzip(&paid)?, Some("gzip")),
    ] {
        let signature = hmac_hex(lab.cx.api.secret.as_bytes(), &body);
        let mut headers: Vec<(&str, &[u8])> = encoding.iter().map(|e| ("content-encoding", e.as_bytes())).collect();
        if path == HOOK {
            headers.push(("x-signature", signature.as_bytes()));
        }
        let a = raw::post(lab.cx.base, path, &headers, &body, Framing::Length, Duration::from_secs(60)).await;
        f.refusal(what, &a, 400, "INVALID_INPUT", "INVALID_BODY");
    }
    let a = raw::post(lab.cx.base, CREATE, &[("content-encoding", b"identity")], &company("d"), Framing::Length, Duration::from_secs(60)).await;
    f.want(a.status == 200, "a plain body with Content-Encoding: identity", "200", a.show());
    let stored: Vec<String> = lab.events().await?.iter().skip(before).map(|e| e.payload["id"].as_str().unwrap_or("").to_string()).collect();
    f.same("ids in the stored events", vec![format!("d{t}")], stored);
    f.done()
}

// blueprint-test: R11-20.event-above-the-limit-of-the-store-is-413
pub async fn large_event(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    let t = lab.tag();
    let a = lab.post(CREATE, json!({ "id": format!("a{t}"), "name": "x".repeat(100_000), "email": "g@example.org" })).await;
    f.want(a.status == 413 && a.body == too_large(), "list-company with a name of 100000 letters", &format!("413 {}", too_large()), a.show());
    f.same("events stored by it", 0, lab.events().await?.len() - before);
    let a = lab.post(CREATE, json!({ "id": format!("b{t}"), "name": "Firma", "email": "g@example.org" })).await;
    f.want(a.status == 200, "the next list-company with a short name", "200", a.show());
    f.done()
}

// ---------------------------------------------------------------- a blocked and a restored event store

/// The sessions on the app's database by the address of their client; the test's own come over the socket and have none.
fn sessions(lab: &Lab<'_>, only: &str) -> Result<BTreeMap<String, usize>> {
    let out = lab.sql(&format!("SELECT client_addr, count(*) FROM pg_stat_activity WHERE datname = current_database() AND client_addr IS NOT NULL {only} GROUP BY 1"))?;
    Ok(out.lines().filter_map(|l| l.split_once('|')).map(|(a, n)| (a.to_string(), n.trim().parse().unwrap_or(0))).collect())
}

// blueprint-test: R11-5.blocked-table-stays-within-the-bound
pub async fn blocked_table(lab: &Lab<'_>) -> Result<Outcome> {
    const LOCKED: u64 = 100;
    lab.shared().await?;
    let mut f = Found::default();
    let first = lab.post("tasks/add-task", json!({ "title": "vorher" })).await;
    if !f.setup("add-task", &first) {
        return f.done();
    }
    lab.spoiled();
    let pg = pg_of(lab.cx.st)?.ok_or_else(|| anyhow!("no PostgreSQL service"))?;
    let address = |role: &str| -> Result<String> { Ok(inspect(&lab.c(role)?, "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}")) };
    let roles = [("api", address("api")?, 10usize), ("worker", address("worker")?, 14)];
    let lock = format!("BEGIN; LOCK TABLE eventstore IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep({LOCKED}); COMMIT");
    let mut holder = Command::new("docker").args(["exec", &lab.c(&pg.svc)?, "psql", "-U", &pg.user, "-d", &pg.db, "-c", &lock]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()?;
    let held = lab.until(30, async || lab.sql("SELECT 1 FROM pg_locks WHERE granted AND mode = 'AccessExclusiveLock' AND relation = 'eventstore'::regclass").ok().filter(|s| s.trim() == "1")).await;
    if held.is_none() {
        let _ = holder.kill();
        bail!("the lock on the table was not taken");
    }
    let over = Arc::new(AtomicBool::new(false));
    let t = lab.tag();
    let mut callers = Vec::new();
    for n in 0..120 {
        let (client, base, over, t) = (lab.cx.api.client.clone(), lab.cx.base.to_string(), over.clone(), t.clone());
        callers.push(tokio::spawn(async move {
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            let mut i = 0;
            while !over.load(Ordering::Relaxed) {
                let id = format!("b{t}-{n}-{i}");
                i += 1;
                let path = if n < 100 { "add-task" } else { "rename-task" };
                let a = Ans::of(client.post(format!("{base}/tasks/{path}")).timeout(Duration::from_secs(120)).header("content-type", "application/json").body(json!({ "id": id, "title": "gesperrt" }).to_string())).await;
                let good = matches!((path, a.status, a.code()), ("add-task", 200, _) | ("rename-task", 409, "ILLEGAL_TRANSITION") | (_, 503, "STORE_UNAVAILABLE"));
                *seen.entry(if good { format!("{path} {}", a.status) } else { format!("wrong: {path} {}", a.show()) }).or_default() += 1;
            }
            seen
        }));
    }
    let (start, mut most, mut unlocked) = (Instant::now(), BTreeMap::new(), None);
    while unlocked.is_none_or(|u: Instant| u.elapsed() < Duration::from_secs(5)) && start.elapsed() < Duration::from_secs(LOCKED + 60) {
        match sessions(lab, "") {
            Ok(now) => {
                for (address, n) in now {
                    let m = most.entry(address).or_insert(0);
                    *m = n.max(*m);
                }
            }
            Err(e) => f.want(false, "the count of the sessions on the server", "an answer of the server", format!("{e:#}")),
        }
        if unlocked.is_none() && holder.try_wait()?.is_some() {
            unlocked = Some(Instant::now());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let _ = holder.kill();
    let _ = holder.wait();
    over.store(true, Ordering::Relaxed);
    let after = Instant::now();
    f.want(unlocked.is_some_and(|u| u.duration_since(start) >= Duration::from_secs(LOCKED - 20)), "setup: the time the table was locked", &format!("about {LOCKED} s"), format!("{:?}", unlocked.map(|u| u.duration_since(start))));
    for (role, address, bound) in &roles {
        let n = most.get(address).copied().unwrap_or(0);
        f.want(n <= bound + 1, &format!("most sessions of the {role} at one time"), &format!("at most {}", bound + 1), n);
        f.note(format!("{role}: at most {n} sessions"));
    }
    f.want(most.get(&roles[0].1).is_some_and(|n| *n > 0), "setup: sessions of the api", "some", json!(most));
    let works = lab.until(60, async || Some(lab.post("tasks/add-task", json!({ "title": "danach" })).await).filter(Ans::ok)).await;
    f.want(works.is_some(), "add-task after the lock, without a restart", "200 within 60 s", "none");
    let l = lab.all_running(60u64.saturating_sub(after.elapsed().as_secs()).max(5)).await;
    f.want(!l.is_empty() && l.iter().all(|e| e["state"] == "running"), "the subscriptions after the lock", "all running within 60 s", json!(l));
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for c in callers {
        for (k, n) in c.await? {
            *seen.entry(k).or_default() += n;
        }
    }
    let wrong: Vec<_> = seen.iter().filter(|(k, _)| k.starts_with("wrong")).take(3).collect();
    f.want(wrong.is_empty(), "the answers while the table is locked and after it", "200, 409 ILLEGAL_TRANSITION or 503 STORE_UNAVAILABLE", format!("{wrong:?}"));
    f.note(format!("answers: {seen:?}"));
    tokio::time::sleep(Duration::from_secs(30)).await;
    let (open, waiting) = (sessions(lab, "")?, sessions(lab, "AND wait_event_type = 'Lock'")?);
    for (role, address, bound) in &roles {
        let n = open.get(address).copied().unwrap_or(0);
        f.want(n <= *bound, &format!("sessions of the {role} 30 s after the last answer"), &format!("at most {bound}"), n);
    }
    f.want(waiting.is_empty(), "sessions that wait for a lock 30 s after the last answer", "none", json!(waiting));
    f.done()
}

/// Sets a running event store back to the state it had when this was made.
struct Restore<'b, 'a> {
    lab: &'b Lab<'a>,
    svc: String,
    /// EventSourcingDB: a container that sees the data directory and holds the copy.
    keeper: Option<(String, String)>,
}

impl<'b, 'a> Restore<'b, 'a> {
    async fn here(lab: &'b Lab<'a>) -> Result<Restore<'b, 'a>> {
        let svc = lab.event_store()?.name;
        if lab.is_pg() {
            return Ok(Restore { lab, svc, keeper: None });
        }
        let es = lab.c(&svc)?;
        let dir = inspect(&es, "{{range .Mounts}}{{.Destination}} {{end}}").split_whitespace().next().map(String::from).ok_or_else(|| anyhow!("{svc} keeps its data in no volume"))?;
        let id = docker(&["run", "-d", "--label", &format!("com.docker.compose.project={}", lab.cx.st.project), "--volumes-from", &es, "-v", "/copy", "--user", "0", "--entrypoint", "sleep", &lab.read_store()?.image, "3600"])?;
        let id = id.split_whitespace().last().unwrap_or("").to_string();
        let r = Restore { lab, svc, keeper: Some((id.clone(), dir.clone())) };
        docker(&["stop", "-t", "30", &es])?;
        docker(&["exec", &id, "sh", "-c", &format!("cp -a {dir}/. /copy/")])?;
        lab.start(&r.svc).await?;
        Ok(r)
    }

    async fn back(&self, keep: i64) -> Result<()> {
        let Some((id, dir)) = &self.keeper else {
            return self.lab.sql(&format!("DELETE FROM eventstore WHERE id > {keep}")).map(|_| ());
        };
        docker(&["kill", &self.lab.c(&self.svc)?])?;
        docker(&["exec", id, "sh", "-c", &format!("find {dir} -mindepth 1 -delete && cp -a /copy/. {dir}/")])?;
        self.lab.start(&self.svc).await
    }
}

impl Drop for Restore<'_, '_> {
    fn drop(&mut self) {
        if let Some((id, _)) = &self.keeper {
            let _ = docker(&["rm", "-f", "-v", id]);
        }
    }
}

// blueprint-test: R11-1.restored-event-store-fires-no-timer
pub async fn restored_event_store(lab: &Lab<'_>) -> Result<Outcome> {
    const DUE_S: i64 = 60;
    lab.fresh().await?;
    lab.spoiled();
    let mut f = Found::default();
    let a = lab.post("billing/start-trial", json!({ "plan": "free", "paid": false })).await;
    if !f.setup("start-trial of the first event", &a) {
        return f.done();
    }
    let kept = lab.events().await?.iter().map(StoredEvent::position).max().ok_or_else(|| anyhow!("no event is stored"))?;
    let restore = Restore::here(lab).await?;
    let l = lab.all_running(90).await;
    f.want(!l.is_empty() && l.iter().all(|e| e["state"] == "running"), "setup: the subscriptions with the first event", "all running", json!(l));
    // The trial of the model ends after 3 s: its armed timer is moved, and a trial that was faster is followed by another one.
    let mut armed = None;
    for _ in 0..6 {
        let a = lab.until(60, async || Some(lab.post("billing/start-trial", json!({ "plan": "pro", "paid": true })).await).filter(Ans::ok)).await;
        let Some(a) = a else { break };
        let moved = lab.js(&format!(
            "let n = 0; for (let i = 0; i < 2000 && !n; i++) {{ if (i) sleep(5); const at = new Date(Date.now() + {ms}).toISOString(); n = d.pm_trial_expiry.updateOne({{_id: {id}, 'timers.trial-end.due': {{$exists: true}}}}, {{$set: {{'timers.trial-end.due': at, nextDue: at}}}}).modifiedCount; }} print(JSON.stringify({{n}}))",
            id = json!(a.id()),
            ms = DUE_S * 1000
        ))?;
        if moved["n"] == 1 {
            armed = Some((a.id(), Instant::now()));
            break;
        }
    }
    let Some((id, at)) = armed else {
        f.want(false, "setup: a trial whose end was moved to 60 s from now", "one of six", "none");
        return f.done();
    };
    let newest = lab.events().await?.iter().map(StoredEvent::position).max().unwrap_or(0);
    let reached = lab.until(40, async || lab.cursor("pm_trial_expiry_1").ok().flatten().filter(|p| *p >= newest)).await;
    f.want(reached.is_some(), "setup: the manager has handled everything", &format!("position {newest}"), json!(lab.cursor("pm_trial_expiry_1").ok().flatten()));
    let d = lab.doc("pm_trial_expiry", &id)?;
    restore.back(kept).await?;
    f.want(at.elapsed() < Duration::from_secs(DUE_S as u64 - 5), "setup: the event store was set back before the timer is due", "in less than 55 s", format!("{:.0} s", at.elapsed().as_secs_f64()));
    f.want(d["timers"].get("trial-end").is_some(), "setup: the instance before that", "an armed `trial-end`", &d);
    tokio::time::sleep(Duration::from_secs(2 * DUE_S as u64).saturating_sub(at.elapsed())).await;
    let events = lab.events().await?;
    f.want(events.len() == 1, "events in the event store 60 s after the timer came due", "the first one only", json!(events.iter().map(|e| format!("{} {}", e.id, e.ty)).collect::<Vec<_>>()));
    // The trial is gone from the event store, so a command of the timer is refused and leaves no event: the record tells.
    let d = lab.doc("pm_trial_expiry", &id)?;
    f.want(d["timers"].get("trial-end").is_some() && d["outbox"] == json!([]), "the instance 60 s after its timer came due", "`trial-end` still armed, nothing owed", &d);
    let s = lab.sub("pm_trial_expiry_1").await;
    f.want(s["state"] == "retrying" || s["state"] == "halted", "the subscription of the manager", "retrying or halted", s);
    f.done()
}
