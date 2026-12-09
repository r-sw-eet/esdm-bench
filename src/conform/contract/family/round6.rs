//! Blueprint round 6 as black-box checks: the process-manager step commit, the send that fails on one
//! instance only, and a feed whose connection breaks (rows R6-1, R6-2f, R6-6 and R6-7).

use super::fault_proxy::{FaultProxy, Mode, Wire};
use super::*;

const PM: &str = "pm_loan_watch_1";
const FAR_REMIND: &str = "2099-01-05T08:00:00Z";
const FAR_DUE: &str = "2099-01-08T17:00:00Z";
const PAST: &str = "2026-01-05T08:00:00.000Z";

fn far_checkout(copy: &str, reader: &str, mail: &str) -> Value {
    json!({ "id": copy, "readerId": reader, "email": mail, "dueAt": FAR_DUE, "remindAt": FAR_REMIND })
}

/// Instance documents (blueprint section 7), by id.
fn instances(stores: &Stores, ids: &[String]) -> Result<BTreeMap<String, Value>> {
    let v = stores.mongo(&format!("print(EJSON.stringify(db.getSiblingDB('app').pm_loan_watch.find({{_id: {{$in: {}}}}}).toArray()))", json!(ids)))?;
    Ok(v.as_array().into_iter().flatten().filter_map(|d| Some((d.get("_id")?.as_str()?.to_string(), d.clone()))).collect())
}

fn plant(stores: &Stores, docs: &[Value]) -> Result<()> {
    let js = format!("const c = db.getSiblingDB('app').pm_loan_watch; for (const d of {}) c.replaceOne({{_id: d._id}}, d, {{upsert: true}}); print(JSON.stringify({{planted: true}}))", json!(docs));
    stores.mongo(&js).map(|_| ())
}

fn live(doc: &Value) -> bool {
    matches!(doc.get("halted"), None | Some(Value::Null) | Some(Value::Bool(false)))
}

fn outbox_len(doc: &Value) -> usize {
    doc.get("outbox").and_then(Value::as_array).map_or(0, Vec::len)
}

/// Opens loans that are due in 2099 and waits until the process manager has stored each instance: the loan ids.
async fn quiet_loans(cx: &Ctx<'_>, stores: &Stores, t: &Tap, tag: &str, copy_ids: &[String], reader: &str) -> Result<Vec<String>> {
    for (i, c) in copy_ids.iter().enumerate() {
        let s = post(cx, "circulation/check-out-copy", far_checkout(c, reader, &format!("r6.{tag}.{i}@example.org"))).await;
        if !s.ok() {
            bail!("setup: check-out answered {}: {}", s.status, s.raw);
        }
    }
    let start = Instant::now();
    loop {
        let loans: Vec<String> = {
            let f = t.feed.lock().unwrap();
            copy_ids.iter().filter_map(|c| chain(&f, c, reader).1.first().cloned()).collect()
        };
        if loans.len() == copy_ids.len() {
            let docs = instances(stores, &loans)?;
            if docs.len() == loans.len() && docs.values().all(|d| d.pointer("/timers/remind/due").is_some()) {
                return Ok(loans);
            }
        }
        if start.elapsed() > Duration::from_secs(60) {
            bail!("setup: the process manager did not arm the reminder of {} loans within 60 s", copy_ids.len());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

fn pm_state(subs: &[Value]) -> Option<String> {
    subs.iter().find(|e| sid(e) == PM).and_then(|e| e.get("state").and_then(Value::as_str)).map(String::from)
}

// ---------------------------------------------------------------- R6-2f: a timer on a record without a position

// blueprint-test: R6-2f.timer-fires-on-record-without-position
pub(in super::super) async fn pm_timer_without_position(cx: &Ctx<'_>) -> Result<Outcome> {
    const BOUND: Duration = Duration::from_secs(30);
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let (mut problems, mut info) = (Vec::new(), Vec::new());
    let tag = tag();
    let t = tap(cx);
    let readers = active_readers(cx, &tag, 1, &mut problems).await;
    let copy_ids = copies(cx, &tag, 1, &mut problems).await;
    if !problems.is_empty() || readers.is_empty() || copy_ids.is_empty() {
        t.close().await;
        return Ok(verdict(problems, info));
    }
    let loan = quiet_loans(cx, &stores, &t, &tag, &copy_ids, &readers[0]).await?.remove(0);
    let reminded = |t: &Tap| t.feed.lock().unwrap().count("borrower-reminded", |e| e.agg_id == loan);
    if reminded(&t) > 0 {
        problems.push("harness: the loan was reminded before the timer was planted".into());
    }
    plant(&stores, &[json!({
        "_id": loan,
        "state": { "id": loan, "copyId": copy_ids[0], "readerId": readers[0], "reminder": PAST, "deadline": FAR_DUE, "heldFor": null, "returned": false },
        "retired": false, "retiredAt": null, "timers": { "remind": { "armingId": format!("planted-{tag}"), "due": PAST } }, "nextDue": PAST, "outbox": [], "halted": null,
    })])?;
    let planted = Instant::now();
    while planted.elapsed() < BOUND && reminded(&t) == 0 {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let after = planted.elapsed().as_secs_f64();
    // A second send needs time to show.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let n = reminded(&t);
    if n != 1 {
        problems.push(format!("R6-2f: a due timer on a record without `position` sent remind-borrower {n} times within {} s, expected exactly once", BOUND.as_secs() + 8));
    }
    match instances(&stores, std::slice::from_ref(&loan))?.get(&loan) {
        None => problems.push("R6-2f: the planted instance is gone".into()),
        Some(d) => {
            if d.pointer("/timers/remind").is_some() {
                problems.push(format!("R6-2f: the fired timer is still in the document: timers {}", d["timers"]));
            }
            if !live(d) {
                problems.push(format!("R6-2f: the instance is halted: {}", d["halted"]));
            }
            if outbox_len(d) > 0 {
                problems.push(format!("R6-2f: the command is still in the outbox: {}", d["outbox"]));
            }
            info.push(format!("document afterwards: position {}, timers {}, halted {}", d.get("position").unwrap_or(&Value::Null), d["timers"], d.get("halted").unwrap_or(&Value::Null)));
        }
    }
    if n > 0 {
        info.push(format!("remind-borrower went out {after:.1} s after planting, {n} time(s)"));
    }
    let feed = t.close().await;
    feed_problems(&feed.lock().unwrap(), &mut problems);
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- R6-6: a failing send halts its instance only

/// A halted-instance entry names the planted command with 3 attempts.
fn halt_entry_problems(place: &str, e: &Value, command: &str) -> Vec<String> {
    let mut p = Vec::new();
    if e.get("attempts").and_then(Value::as_u64) != Some(3) {
        p.push(format!("R6-6: {place} shows attempts {}, expected 3: {e}", e.get("attempts").unwrap_or(&Value::Null)));
    }
    let ty = e.pointer("/command/type").and_then(Value::as_str).unwrap_or("");
    if e.pointer("/command/id").and_then(Value::as_str) != Some(command) || !label_is(&label(ty), "charge-fine") {
        p.push(format!("R6-6: {place} does not name the command {{id: {command}, type: charge-fine}}: {e}"));
    }
    p
}

fn halted_entry_of(body: &Value, instance: &str) -> Option<Value> {
    body.get("haltedProcesses")?.as_array()?.iter().find(|e| e.get("instance").and_then(Value::as_str) == Some(instance)).cloned()
}

// blueprint-test: R6-6.send-throw-counts-on-instance
pub(in super::super) async fn pm_send_halts_instance_only(cx: &Ctx<'_>) -> Result<Outcome> {
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let (mut problems, mut info) = (Vec::new(), Vec::new());
    let tag = tag();
    let t = tap(cx);
    let readers = active_readers(cx, &tag, 2, &mut problems).await;
    let copy_ids = copies(cx, &tag, 2, &mut problems).await;
    if !problems.is_empty() || readers.len() < 2 || copy_ids.len() < 2 {
        t.close().await;
        return Ok(verdict(problems, info));
    }
    let loan = quiet_loans(cx, &stores, &t, &tag, &copy_ids[..1], &readers[0]).await?.remove(0);
    let (bad, good) = (format!("r6-bad-{tag}"), format!("r6-good-{tag}"));
    let (bad_cmd, good_cmd) = (format!("loan-watch:{bad}:7:0"), format!("loan-watch:{good}:7:0"));
    let doc = |id: &str, out: Value| json!({ "_id": id, "state": { "id": id, "copyId": copy_ids[0], "readerId": readers[0], "reminder": null, "deadline": null, "heldFor": null, "returned": false },
        "position": 0, "retired": false, "retiredAt": null, "timers": {}, "nextDue": null, "outbox": [out], "halted": null });
    // An amount that is no integer is INVALID_INPUT, which the blueprint's error table counts.
    let bad_data = json!({ "readerId": readers[0], "loanId": loan, "amount": "zwei" });
    let http = post(cx, "fines/charge-fine", bad_data.clone()).await;
    info.push(format!("the same command over HTTP: {} {}", http.status, brief(&http.raw, 200)));
    plant(&stores, &[
        doc(&bad, json!({ "id": bad_cmd, "command": "charge-fine", "type": "library.fine.charge-fine", "data": bad_data })),
        doc(&good, json!({ "id": good_cmd, "command": "remind-borrower", "type": "library.loan.remind-borrower", "data": { "id": loan } })),
    ])?;
    let start = Instant::now();
    let mut not_running: BTreeSet<String> = BTreeSet::new();
    let mut entry = None;
    while start.elapsed() < Duration::from_secs(60) {
        if let Some(s) = pm_state(&subscriptions(cx).await).filter(|s| s != "running") {
            not_running.insert(s);
        }
        entry = get_json(cx, "health", Duration::from_secs(5)).await.and_then(|(_, b, _)| halted_entry_of(&b, &bad));
        if entry.is_some() && t.feed.lock().unwrap().count("borrower-reminded", |e| e.agg_id == loan) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    info.push(format!("{:.1} s after planting: {}", start.elapsed().as_secs_f64(), entry.as_ref().map_or("no halt on /health".to_string(), |e| brief(&e.to_string(), 400))));
    // The halt must stay and the process manager must still follow its feed.
    let s = post(cx, "circulation/check-out-copy", overdue_checkout(&copy_ids[1], &readers[1], &format!("r6.{tag}.next@example.org"))).await;
    if !s.ok() {
        problems.push(format!("check-out after the halt answered {}: {}", s.status, s.raw));
    }
    let (c1, r1) = (copy_ids[1].clone(), readers[1].clone());
    if !wait_feed(&t.feed, Duration::from_secs(60), move |f| chain(f, &c1, &r1).0.iter().all(|n| *n >= 1)).await {
        problems.push(format!("R6-6: with one instance failing, a new loan does not run its chain within 60 s: {:?} of {CHAIN:?}", chain(&t.feed.lock().unwrap(), &copy_ids[1], &readers[1]).0));
    }
    match get_json(cx, "health", Duration::from_secs(5)).await.and_then(|(_, b, _)| halted_entry_of(&b, &bad)) {
        Some(e) => problems.extend(halt_entry_problems("/health haltedProcesses", &e, &bad_cmd)),
        None => problems.push(format!("R6-6: /health haltedProcesses does not name instance {bad}, whose command is INVALID_INPUT on every send")),
    }
    let o = ops(cx, &["status"]);
    match o.json.as_ref().and_then(|j| halted_entry_of(j, &bad)) {
        Some(e) => problems.extend(halt_entry_problems("`ops status`", &e, &bad_cmd)),
        None => problems.push(format!("R6-6: `ops status` (exit {}) does not name instance {bad}: {}", o.code, o.text)),
    }
    let subs = subscriptions(cx).await;
    let now = pm_state(&subs);
    if let Some(s) = now.clone().filter(|s| s != "running") {
        not_running.insert(s);
    }
    if now.is_none() || !not_running.is_empty() {
        problems.push(format!("R6-6: the subscription {PM} did not stay `running` (seen: {not_running:?}, last {now:?}): the failure belongs to the instance"));
    }
    let docs = instances(&stores, &[bad.clone(), good.clone()])?;
    if let Some(d) = docs.get(&bad) {
        info.push(format!("bad instance: halted {}, outbox {}, failures {}", brief(&d["halted"].to_string(), 300), outbox_len(d), d.get("failures").unwrap_or(&Value::Null)));
        if live(d) {
            problems.push(format!("R6-6: the instance with the refused command is not halted; its outbox holds {} command(s), failures {}", outbox_len(d), d.get("failures").unwrap_or(&Value::Null)));
        }
    }
    let n = t.feed.lock().unwrap().count("borrower-reminded", |e| e.agg_id == loan);
    if n != 1 {
        problems.push(format!("R6-6: the good instance's remind-borrower was sent {n} times, expected exactly once"));
    }
    match docs.get(&good) {
        Some(d) if live(d) && outbox_len(d) == 0 => {}
        d => problems.push(format!("R6-6: the good instance is not live with an empty outbox: {}", brief(&d.cloned().unwrap_or(Value::Null).to_string(), 300))),
    }
    let fines = t.feed.lock().unwrap().count("fine-charged", |e| has_string(&e.payload, &loan));
    if fines > 0 {
        problems.push(format!("R6-6: charge-fine with the amount \"zwei\" was accepted {fines} time(s)"));
    }
    let feed = t.close().await;
    feed_problems(&feed.lock().unwrap(), &mut problems);
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- R6-7: a broken feed connection is an outage

/// The worker's environment with the store's host and port pointed at the proxy.
fn proxied_env(env: &BTreeMap<String, String>, host: &str, port: u16, to: &str, to_port: u16) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in env {
        let joined = v.replace(&format!("{host}:{port}"), &format!("{to}:{to_port}"));
        if &joined != v {
            out.insert(k.clone(), joined);
        } else if v == host {
            out.insert(k.clone(), to.to_string());
            if let Some(p) = k.strip_suffix("HOST").map(|p| format!("{p}PORT")) {
                out.insert(p, to_port.to_string());
            }
        }
    }
    out
}

/// The address the worker's network reaches this process at, and the store's own address.
fn network_of(c: &str) -> Result<(String, String)> {
    let s = inspect(c, "{{range .NetworkSettings.Networks}}{{.Gateway}} {{.IPAddress}}\n{{end}}");
    let mut p = s.split_whitespace();
    match (p.next(), p.next()) {
        (Some(gw), Some(ip)) => Ok((gw.to_string(), ip.to_string())),
        _ => bail!("no network address for the store: {s:?}"),
    }
}

/// Recreates the worker (`replicas` of it) with the store `svc` behind a relay; also the variables it changed.
pub(super) async fn worker_through_proxy(cx: &Ctx<'_>, svc: &str, port: u16, wire: Wire, replicas: usize) -> Result<(FaultProxy, Vec<String>)> {
    const ALIAS: &str = "store-proxy";
    let (gateway, ip) = network_of(&container(cx.st, svc)?)?;
    let proxy = FaultProxy::start(&gateway, format!("{ip}:{port}"), wire).await?;
    let worker = services(cx.st)?.into_iter().find(|s| s.name == "worker").ok_or_else(|| anyhow!("the stack has no worker service"))?;
    let env = proxied_env(&worker.env, svc, port, ALIAS, proxy.port);
    if env.is_empty() {
        bail!("no variable of the worker names the store {svc}:{port}");
    }
    let over = json!({ "services": { "worker": { "environment": env, "extra_hosts": [format!("{ALIAS}:{gateway}")] } } });
    std::fs::write(cx.st.compose_dir.join("compose.ct.yaml"), serde_yaml::to_string(&over)?)?;
    let out = Command::new("docker")
        .args(["compose", "-p", &cx.st.project, "-f", "compose.bench.yaml", "-f", "compose.ct.yaml", "up", "-d", "--no-deps", "--force-recreate", "--scale", &format!("worker={replicas}"), "worker"])
        .current_dir(&cx.st.compose_dir)
        .output()?;
    if !out.status.success() {
        bail!("recreate the worker behind the proxy: {}", brief(&String::from_utf8_lossy(&out.stderr), 300));
    }
    Ok((proxy, env.into_keys().collect()))
}

/// Failure counts the app has stored for its subscriptions (blueprint SubscriptionDoc `failures`, `attempts`).
fn stored_failures(stores: &Stores, ids: &BTreeSet<String>) -> Result<(usize, Vec<String>)> {
    let v = stores.mongo(&format!(
        "const d = db.getSiblingDB('app'); const out = []; for (const n of d.getCollectionNames()) for (const x of d.getCollection(n).find({{_id: {{$in: {}}}}}).toArray()) out.push({{id: x._id, failures: x.failures ?? null}}); print(EJSON.stringify(out))",
        json!(ids)
    ))?;
    let rows = v.as_array().cloned().unwrap_or_default();
    let counted = |f: &Value| match f {
        Value::Null => false,
        Value::Object(o) => !o.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    };
    Ok((rows.len(), rows.iter().filter(|r| counted(&r["failures"])).map(|r| format!("{} {}", r["id"].as_str().unwrap_or("?"), r["failures"])).collect()))
}

async fn add_tasks(cx: &Ctx<'_>, tag: &str, from: usize, n: usize, ids: &mut BTreeSet<String>, problems: &mut Vec<String>) {
    for s in fire_all(cx.api, (from..from + n).map(|i| ("tasks/add-task".to_string(), json!({ "title": format!("Cut {tag} {i:03}") }))).collect()).await {
        match s.id.clone().filter(|_| s.ok()) {
            Some(id) => {
                ids.insert(id);
            }
            None => problems.push(format!("harness: add-task answered {}: {}", s.status, s.raw)),
        }
    }
}

// blueprint-test: R6-7.feed-transport-failure-is-transient
pub(in super::super) async fn feed_transport_cut(cx: &Ctx<'_>) -> Result<Outcome> {
    /// More cuts in a row than DETERMINISTIC_ATTEMPTS; one read may serve every subscription.
    const CUTS: usize = 4;
    /// The pauses 0.5, 1, 2 and 4 s fit in, so a subscription with its own feed meets as many.
    const PHASE: Duration = Duration::from_secs(12);
    if cx.app != "todo" {
        return Ok(skip("run it with --app todo, whose worker only reads the event store"));
    }
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let (mut problems, mut info) = (Vec::new(), Vec::new());
    let tag = tag();
    let es = event_store(cx.st)?;
    let (wire, port) = if es.image.contains("eventsourcingdb") { (Wire::Esdb, 3000) } else { (Wire::Postgres, 5432) };
    let (proxy, vars) = worker_through_proxy(cx, &es.name, port, wire, 1).await?;
    ready(cx, cx.boot_timeout).await?;
    let worker = container(cx.st, "worker")?;
    let started = inspect(&worker, "{{.State.StartedAt}}");
    let mut ids = BTreeSet::new();
    add_tasks(cx, &tag, 0, 20, &mut ids, &mut problems).await;
    if wait_total(cx, "tasks/list-tasks?pageSize=1", |n| n == 20, Duration::from_secs(60)).await.is_none() {
        problems.push("harness: the first 20 tasks did not reach list-tasks through the passing proxy".into());
        return Ok(verdict(problems, info));
    }
    if proxy.counts.feeds.load(Ordering::Relaxed) == 0 {
        problems.push("harness: no feed request went through the proxy, so nothing can be cut".into());
        return Ok(verdict(problems, info));
    }
    let subs: BTreeSet<String> = subscriptions(cx).await.iter().map(sid).collect();
    let mut halted: BTreeMap<String, String> = BTreeMap::new();
    let mut counted: BTreeSet<String> = BTreeSet::new();
    let mut retrying: BTreeSet<String> = BTreeSet::new();
    let mut next = 20;
    for (mode, name) in [(Mode::CutBody, "mid-body"), (Mode::CutRequest, "on the request"), (Mode::CutBodyStart, "after one body byte")] {
        let counter = if mode == Mode::CutRequest { &proxy.counts.request_cuts } else { &proxy.counts.body_cuts };
        let before = counter.load(Ordering::Relaxed);
        proxy.set(mode);
        let start = Instant::now();
        while (start.elapsed() < PHASE || counter.load(Ordering::Relaxed) - before < CUTS) && start.elapsed() < Duration::from_secs(90) {
            add_tasks(cx, &tag, next, 2, &mut ids, &mut problems).await;
            next += 2;
            for e in subscriptions(cx).await {
                match e.get("state").and_then(Value::as_str) {
                    Some("halted") => {
                        halted.entry(sid(&e)).or_insert_with(|| format!("{}, attempts {}", state(&e), e.get("attempts").unwrap_or(&Value::Null)));
                    }
                    Some("retrying") => {
                        retrying.insert(sid(&e));
                        // A transient failure never counts, and not every target keeps its count in `failures`.
                        if let Some(n) = e.get("attempts").and_then(Value::as_u64).filter(|n| *n > 0) {
                            counted.insert(format!("{} attempts {n}, {}", sid(&e), state(&e)));
                        }
                    }
                    _ => {}
                }
            }
            counted.extend(stored_failures(&stores, &subs)?.1);
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        let cuts = counter.load(Ordering::Relaxed) - before;
        info.push(format!("{cuts} feed calls cut {name} in {:.0} s", start.elapsed().as_secs_f64()));
        if cuts < CUTS {
            problems.push(format!("harness: only {cuts} of {CUTS} feed calls were cut {name}, the check proved nothing"));
        }
        // The next phase meets a feed that runs.
        proxy.set(Mode::Pass);
        let want_rows = ids.len() as u64;
        if wait_total(cx, "tasks/list-tasks?pageSize=1", |n| n == want_rows, Duration::from_secs(60)).await.is_none() {
            problems.push(format!("R6-7: 60 s after the feed was cut {name}, list-tasks holds {:?} of {want_rows} tasks", total(cx, "tasks/list-tasks?pageSize=1").await));
            break;
        }
    }
    proxy.set(Mode::Pass);
    add_tasks(cx, &tag, next, 20, &mut ids, &mut problems).await;
    let gone: Vec<String> = ids.iter().take(10).cloned().collect();
    for s in fire_all(cx.api, gone.iter().map(|id| ("tasks/delete-task".to_string(), json!({ "id": id }))).collect()).await.iter().filter(|s| !s.ok()) {
        problems.push(format!("harness: delete-task answered {}: {}", s.status, s.raw));
    }
    let kept = (ids.len() - gone.len()) as u64;
    let settled = wait_total(cx, "tasks/list-tasks?pageSize=1", |n| n == kept, Duration::from_secs(90)).await.is_some()
        && wait_total(cx, "tasks/list-deleted-tasks?pageSize=1", |n| n == gone.len() as u64, Duration::from_secs(60)).await.is_some();
    if !settled {
        problems.push(format!("R6-7: the read side holds {:?} tasks and {:?} deleted tasks, the writes make {kept} and {}", total(cx, "tasks/list-tasks?pageSize=1").await, total(cx, "tasks/list-deleted-tasks?pageSize=1").await, gone.len()));
    }
    let rows: Vec<String> = all_rows(cx, "tasks/list-tasks").await.iter().filter_map(|r| r.get("id").and_then(Value::as_str).map(String::from)).collect();
    let want: BTreeSet<String> = ids.iter().filter(|i| !gone.contains(i)).cloned().collect();
    if rows.len() != want.len() || rows.iter().cloned().collect::<BTreeSet<_>>() != want {
        problems.push(format!("R6-7: list-tasks lists {} rows, the writes make {} tasks", rows.len(), want.len()));
    }
    let bad = |l: &[Value]| -> Vec<String> {
        l.iter().filter(|e| e.get("state").and_then(Value::as_str) != Some("running") || e.get("attempts").and_then(Value::as_u64) != Some(0)).map(|e| format!("{} {}, attempts {}", sid(e), state(e), e.get("attempts").unwrap_or(&Value::Null))).collect()
    };
    let start = Instant::now();
    let mut last = subscriptions(cx).await;
    while (last.len() != subs.len() || !bad(&last).is_empty()) && start.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        last = subscriptions(cx).await;
    }
    if last.len() != subs.len() || !bad(&last).is_empty() {
        problems.push(format!("R6-7: after the cuts not every subscription is `running` with attempts 0 ({} of {} listed): {}", last.len(), subs.len(), bad(&last).join("; ")));
    }
    for (id, s) in &halted {
        problems.push(format!("R6-7: the broken connection halted {id} ({s})"));
    }
    let (docs, left) = stored_failures(&stores, &subs)?;
    if docs < subs.len() {
        problems.push(format!("harness: only {docs} stored documents for {} subscriptions, the failure counts cannot be read", subs.len()));
    }
    if !left.is_empty() {
        problems.push(format!("R6-7: stored failures after the feed came back: {}", left.join("; ")));
    }
    if !counted.is_empty() {
        problems.push(format!("R6-7: a broken connection was counted as a failure: {}", counted.iter().take(4).cloned().collect::<Vec<_>>().join("; ")));
    }
    let now = inspect(&container(cx.st, "worker")?, "{{.State.StartedAt}}");
    if now != started {
        problems.push(format!("R6-7: the worker exited during the cuts ({} restarts, last started at {now})", inspect(&worker, "{{.RestartCount}}")));
    }
    info.push(format!("{wire:?} behind the proxy ({}); {} of {} subscriptions showed `retrying`; {} tasks written, {} deleted, {} open feeds closed", vars.join(", "), retrying.len(), subs.len(), ids.len(), gone.len(), proxy.counts.open_cuts.load(Ordering::Relaxed)));
    if !problems.is_empty() {
        let c = container(cx.st, "worker")?;
        info.extend(logs_since(&c, &started).lines().filter(|l| ERROR_WORDS.iter().chain(&["ncaught"]).any(|w| l.contains(w))).take(6).map(|l| brief(l, 300)));
    }
    Ok(verdict(problems, info))
}

// ---------------------------------------------------------------- R6-1: two workers step one instance

// blueprint-test: R6-1.stale-step-keeps-queued-command
pub(in super::super) async fn pm_concurrent_steps(cx: &Ctx<'_>) -> Result<Outcome> {
    const WAVES: usize = 10;
    const PER_WAVE: usize = 12;
    const LOANS: usize = WAVES * PER_WAVE;
    reset(cx).await?;
    let stores = Stores::detect(cx.st)?;
    let (mut problems, mut info) = (Vec::new(), Vec::new());
    let tag = tag();
    let Some((mongo, Kind::Mongo)) = stores.read.clone() else {
        return Ok(skip("the read store is not MongoDB"));
    };
    let (proxy, _) = worker_through_proxy(cx, &mongo, 27017, Wire::Jitter, 2).await?;
    let workers = || -> Result<Vec<String>> { Ok(stack::compose(cx.st, &["ps", "-q", "worker"], false)?.lines().map(str::trim).filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_hexdigit())).map(String::from).collect()) };
    let pair = workers()?;
    if pair.len() != 2 {
        bail!("expected 2 workers, {} run", pair.len());
    }
    for c in &pair {
        if !wait_container(c, "", Duration::from_secs(120)).await {
            problems.push(format!("a worker is not up beside the other: {}", inspect(c, "{{.State.Status}} exit {{.State.ExitCode}}")));
        }
    }
    let began: Vec<String> = pair.iter().map(|c| inspect(c, "{{.State.StartedAt}}")).collect();
    let readers = active_readers(cx, &tag, LOANS, &mut problems).await;
    let copy_ids = copies(cx, &tag, LOANS, &mut problems).await;
    if !problems.is_empty() || readers.len() < LOANS || copy_ids.len() < LOANS {
        return Ok(verdict(problems, info));
    }
    // Opened after the setup, whose burst a fast target writes faster than the 50-row window can show.
    let t = tap(cx);
    // Each new loan meets its holds at once, while both workers fire its timers and apply its events.
    let stop = Arc::new(AtomicBool::new(false));
    let holder = {
        let (api, feed, stop, tag) = (cx.api.clone(), t.feed.clone(), stop.clone(), tag.clone());
        tokio::spawn(async move {
            let mut done: HashSet<String> = HashSet::new();
            let mut sent = Vec::new();
            while !stop.load(Ordering::Relaxed) && done.len() < LOANS {
                let fresh: Vec<String> = feed.lock().unwrap().log.iter().filter(|e| label_is(&e.label, "loan-opened") && !done.contains(&e.agg_id)).map(|e| e.agg_id.clone()).collect();
                for loan in fresh {
                    let cmds = (0..3).map(|k| ("circulation/place-hold".to_string(), json!({ "id": loan, "heldFor": format!("r6-{tag}-{k}") }))).collect();
                    done.insert(loan);
                    sent.extend(burst(&api, cmds).await);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            sent
        })
    };
    for w in 0..WAVES {
        let range = w * PER_WAVE..(w + 1) * PER_WAVE;
        for s in fire_all(cx.api, range.map(|i| ("circulation/check-out-copy".to_string(), overdue_checkout(&copy_ids[i], &readers[i], &format!("r6.{tag}.{i}@example.org")))).collect()).await.iter().filter(|s| !s.ok()) {
            problems.push(format!("check-out answered {}: {}", s.status, s.raw));
        }
        tokio::time::sleep(Duration::from_millis(900)).await;
    }
    let all_run = |f: &Feed| (0..LOANS).all(|i| chain(f, &copy_ids[i], &readers[i]).0.iter().all(|n| *n >= 1));
    wait_feed(&t.feed, Duration::from_secs(180), all_run).await;
    stop.store(true, Ordering::Relaxed);
    let holds = holder.await.unwrap_or_default();
    let loans: Vec<(usize, String)> = {
        let f = t.feed.lock().unwrap();
        (0..LOANS).filter_map(|i| chain(&f, &copy_ids[i], &readers[i]).1.first().map(|l| (i, l.clone()))).collect()
    };
    // In small groups: the event window shows 50 rows.
    for group in loans.chunks(8) {
        for s in fire_all(cx.api, group.iter().map(|(_, l)| ("circulation/return-loan".to_string(), json!({ "id": l, "returnedOn": "2026-01-10" }))).collect()).await.iter().filter(|s| !s.ok()) {
            problems.push(format!("return-loan answered {}: {}", s.status, s.raw));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let after = |f: &Feed, i: usize| f.count("copy-held", |e| e.agg_id == copy_ids[i]) + f.count("copy-shelved", |e| e.agg_id == copy_ids[i]);
    wait_feed(&t.feed, Duration::from_secs(60), |f| (0..LOANS).all(|i| after(f, i) >= 1)).await;
    // A second send needs time to show.
    settle(&t.feed, Duration::from_secs(20), |_| true).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let ids: Vec<String> = loans.iter().map(|(_, l)| l.clone()).collect();
    let docs = instances(&stores, &ids)?;
    let feed = t.close().await;
    let f = feed.lock().unwrap();
    let mut wrong = Vec::new();
    for i in 0..LOANS {
        let (counts, _) = chain(&f, &copy_ids[i], &readers[i]);
        let (held, shelved) = (f.count("copy-held", |e| e.agg_id == copy_ids[i]), f.count("copy-shelved", |e| e.agg_id == copy_ids[i]));
        let on_hold = f.count("hold-placed", |e| loans.iter().any(|(j, l)| *j == i && *l == e.agg_id));
        let want = (on_hold.min(1), 1 - on_hold.min(1));
        if counts != [1; 5] || (held, shelved) != want {
            wrong.push(format!("loan {i}: {CHAIN:?} {counts:?}, copy-held {held}, copy-shelved {shelved} with {on_hold} hold(s)"));
        }
    }
    if !wrong.is_empty() {
        problems.push(format!("R6-1: with two workers {} of {LOANS} loans did not get every owed command exactly once: {}", wrong.len(), wrong.iter().take(5).cloned().collect::<Vec<_>>().join("; ")));
    }
    let stuck: Vec<String> = docs.iter().filter(|(_, d)| !live(d) || outbox_len(d) > 0).map(|(id, d)| format!("{id}: halted {}, outbox {}", d.get("halted").unwrap_or(&Value::Null), d["outbox"])).collect();
    if docs.len() != loans.len() || !stuck.is_empty() {
        problems.push(format!("R6-1: {} of {} instances stored, {} halted or with a command left: {}", docs.len(), loans.len(), stuck.len(), brief(&stuck.join("; "), 500)));
    }
    let now: Vec<String> = pair.iter().map(|c| inspect(c, "{{.State.StartedAt}}")).collect();
    if now != began || workers()?.len() != 2 {
        problems.push(format!("a worker stopped or started again during the check: {began:?} then {now:?}"));
    }
    feed_problems(&f, &mut problems);
    info.push(format!("2 workers, {} requests to the read store, one in seven delayed by 250 ms, {LOANS} overdue loans in {WAVES} waves, {} place-holds ({} accepted), {} returned, {} events", proxy.counts.feeds.load(Ordering::Relaxed), holds.len(), holds.iter().filter(|s| s.ok()).count(), loans.len(), f.log.len()));
    Ok(verdict(problems, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_reaches_the_store_through_the_proxy_in_every_spelling() {
        let env = |l: &[(&str, &str)]| l.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let go = |e| proxied_env(&e, "eventstore", 5432, "feed-proxy", 4000);
        assert_eq!(go(env(&[("DATABASE_URL", "postgres://app:app@eventstore:5432/app"), ("MONGO_URL", "mongodb://readstore:27017")])), env(&[("DATABASE_URL", "postgres://app:app@feed-proxy:4000/app")]));
        assert_eq!(go(env(&[("DB_HOST", "eventstore"), ("DB_PORT", "5432")])), env(&[("DB_HOST", "feed-proxy"), ("DB_PORT", "4000")]));
    }

    #[test]
    fn a_halt_names_the_command_and_three_attempts() {
        let e = json!({ "instance": "i", "command": { "id": "c", "type": "charge-fine" }, "attempts": 3 });
        assert!(halt_entry_problems("x", &e, "c").is_empty());
        assert_eq!(halt_entry_problems("x", &json!({ "instance": "i", "command": null, "attempts": 1 }), "c").len(), 2);
    }
}
