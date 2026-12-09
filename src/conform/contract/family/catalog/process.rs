//! Process managers (0006): timers, the stored instance and what a worker does with one it finds.

use super::super::*;
use super::lab::{Found, Lab, StoredEvent};

pub const FAR: &str = "2099-01-01T00:00:00.000Z";
pub const FAR_DUE: &str = "2099-02-01T00:00:00.000Z";
pub const LONG_AGO: &str = "2020-01-01T00:00:00.000Z";
pub const PM: &str = "pm_loan_watch";
const FIELDS: [&str; 9] = ["_id", "halted", "nextDue", "outbox", "position", "retired", "retiredAt", "state", "timers"];

/// Opens a loan that is due in 2099 and reminds at `remind`: its id.
pub async fn open_loan(lab: &Lab<'_>, f: &mut Found, remind: &str) -> Option<String> {
    let t = lab.tag();
    let body = json!({ "copyId": format!("copy-{t}"), "readerId": format!("reader-{t}"), "email": format!("{t}@example.org"), "title": format!("Titel {t}"), "dueAt": FAR_DUE, "remindAt": remind });
    let a = lab.post("circulation/open-loan", body).await;
    f.setup("open-loan", &a).then(|| a.id())
}

/// An open loan whose instance is stored with its reminder armed: the instance.
pub async fn watched_loan(lab: &Lab<'_>, f: &mut Found) -> Option<Value> {
    let id = open_loan(lab, f, FAR).await?;
    let d = lab.wait_doc(PM, &id, 60, |d| d["timers"].get("remind").is_some()).await;
    f.want(d["timers"].get("remind").is_some(), "setup: the instance of an open loan", "an armed `remind` within 60 s", &d);
    d["timers"].get("remind").is_some().then_some(d)
}

pub async fn renew(lab: &Lab<'_>, f: &mut Found, loan: &str, month: usize) -> bool {
    let a = lab.post("circulation/renew-loan", json!({ "id": loan, "remindAt": format!("2099-{month:02}-01T00:00:00.000Z"), "dueAt": format!("2099-{month:02}-20T00:00:00.000Z") })).await;
    f.setup("renew-loan", &a)
}

pub fn id_of(doc: &Value) -> String {
    doc["_id"].as_str().unwrap_or("").to_string()
}

pub fn with(doc: &Value, changes: Value) -> Value {
    let mut d = doc.clone();
    for (k, v) in changes.as_object().into_iter().flatten() {
        d[k] = v.clone();
    }
    d
}

/// An owed `charge-fine` for the loan of this instance.
pub fn owed_fine(doc: &Value, n: usize, amount: i64) -> Value {
    let loan = id_of(doc);
    json!({ "id": format!("loan-watch:{loan}:{n}:0"), "command": "charge-fine", "type": "library.fine.charge-fine",
        "data": { "id": format!("fine-{n}-{loan}"), "loanId": loan, "readerId": doc["state"]["readerId"], "amount": amount } })
}

/// The fines charged for a loan, by amount.
pub async fn fines(lab: &Lab<'_>, loan: &str) -> Result<Vec<i64>> {
    Ok(lab.events().await?.iter().filter(|e| e.is("fine-charged") && e.payload["loanId"] == loan).filter_map(|e| e.payload["amount"].as_f64()).map(|a| a as i64).collect())
}

fn time(v: &Value) -> bool {
    v.as_str().is_some_and(|t| chrono::DateTime::parse_from_rfc3339(t).is_ok())
}

/// What is wrong with a live instance against the table of section 7; an event step alone writes no outbox and no halt.
fn instance_problems(d: &Value, step_only: bool) -> Vec<String> {
    let mut p = Vec::new();
    let keys: BTreeSet<&str> = d.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
    let want: BTreeSet<&str> = FIELDS.into_iter().collect();
    let missing = |k: &str| step_only && d.get(k).is_none();
    if !want.iter().all(|k| keys.contains(k) || (["outbox", "halted"].contains(k) && missing(k))) || !keys.is_subset(&want) {
        p.push(format!("keys {keys:?} instead of {want:?}"));
    }
    let timers = d["timers"].as_object();
    let dues: Vec<&str> = timers.into_iter().flatten().filter_map(|(_, t)| t["due"].as_str()).collect();
    for (ok, what) in [
        (d["_id"].is_string(), "_id is not a text"),
        (d["state"].is_object(), "state is not an object"),
        (d["position"].is_i64() || d["position"].is_u64(), "position is not an integer"),
        (d["retired"].is_boolean(), "retired is not a boolean"),
        (d["retiredAt"].is_null() || d["retiredAt"].is_i64(), "retiredAt is neither null nor an integer"),
        (timers.is_some_and(|t| t.values().all(|x| x["armingId"].is_string() && time(&x["due"]) && x.as_object().is_some_and(|o| o.len() == 2))), "timers is not name -> {armingId, due}"),
        (d["nextDue"].as_str() == dues.iter().min().copied(), "nextDue is not the earliest due"),
        (d["outbox"].is_array() || missing("outbox"), "outbox is not a list"),
        (d["halted"].is_null(), "halted is not null"),
    ] {
        if !ok {
            p.push(what.to_string());
        }
    }
    p
}

// blueprint-test: S7.stored-instance-has-exactly-the-fields
pub async fn stored_fields(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    if let Some(d) = watched_loan(lab, &mut f).await {
        let p = instance_problems(&d, false);
        f.want(p.is_empty(), "the instance of a loan that reminds in 2099", "the shape of section 7", format!("{}: {d}", p.join("; ")));
        f.eq("its outbox", json!([]), &d["outbox"]);
        f.want(d["timers"]["remind"]["due"] == d["nextDue"], "its nextDue", "timers.remind.due", &d);
    }
    if let Some(id) = open_loan(lab, &mut f, LONG_AGO).await {
        let d = lab.wait_doc(PM, &id, 60, |d| d["timers"].get("overdue").is_some() && d["outbox"] == json!([])).await;
        let p = instance_problems(&d, false);
        f.want(p.is_empty(), "the instance of a loan whose reminder was due at once", "the shape of section 7", format!("{}: {d}", p.join("; ")));
    }
    f.done()
}

/// Stops the worker, replaces one instance, and leaves the worker stopped.
fn plant_stopped(lab: &Lab<'_>, doc: &Value) -> Result<()> {
    lab.stop("worker")?;
    lab.put(PM, std::slice::from_ref(doc))
}

async fn halts(lab: &Lab<'_>, f: &mut Found) {
    let h = lab.health().await;
    f.eq("haltedProcesses in /health", json!([]), &h.body["haltedProcesses"]);
    f.eq("haltedSubscriptions in /health", json!([]), &h.body["haltedSubscriptions"]);
}

/// Whether an index finds the instances that owe a command: it starts with `outbox`, or holds only those.
fn finds_owed(index: &(String, Vec<String>, Value)) -> bool {
    let outbox = |k: &str| k == "outbox" || k.starts_with("outbox.");
    index.1.first().is_some_and(|k| outbox(k)) || index.2["partialFilterExpression"].as_object().is_some_and(|o| o.keys().any(|k| outbox(k)))
}

/// The document of an instance while it owes a command: the read store refuses the write that clears the outbox.
async fn owing_instance(lab: &Lab<'_>, f: &mut Found) -> Result<Value> {
    let due = (chrono::Utc::now() + chrono::Duration::seconds(10)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let Some(id) = open_loan(lab, f, &due).await else { return Ok(Value::Null) };
    lab.wait_doc(PM, &id, 60, |d| d["timers"].get("remind").is_some()).await;
    lab.spoiled();
    lab.validate(PM, Some(&format!("{{$or: [{{_id: {{$ne: {}}}}}, {{'timers.remind': {{$exists: true}}}}, {{'outbox.0': {{$exists: true}}}}]}}", json!(id))))?;
    let d = lab.wait_doc(PM, &id, 60, |d| d["outbox"].as_array().is_some_and(|o| !o.is_empty())).await;
    lab.validate(PM, None)?;
    Ok(d)
}

// blueprint-test: S7.tick-has-its-indexes
pub async fn tick_indexes(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let all = lab.indexes(PM)?;
    let shown = all.iter().map(|i| i.2.to_string()).collect::<Vec<_>>().join(" | ");
    f.want(all.iter().any(|i| i.1.first().is_some_and(|k| k == "nextDue")), "indexes of pm_loan_watch", "one that starts with nextDue", &shown);
    let mut owed = all.iter().any(finds_owed);
    let known = [&FIELDS[..], &["failures", "stepFailures", "failingStep", "parked"]].concat();
    let own: Vec<&String> = all.iter().filter_map(|i| i.1.first()).filter(|k| !known.contains(&k.split('.').next().unwrap_or(""))).collect();
    if !owed && !own.is_empty() {
        // A field of the generator's own counts only when an instance that owes a command has it.
        let d = owing_instance(lab, &mut f).await?;
        owed = own.iter().any(|k| d.pointer(&format!("/{}", k.replace('.', "/"))).is_some_and(|v| !v.is_null()));
    }
    f.want(owed, "indexes of pm_loan_watch", "one that finds the instances with a command in outbox", &shown);
    f.done()
}

// blueprint-test: S7.older-record-reads-as-fresh
pub async fn older_record(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(d) = watched_loan(lab, &mut f).await else { return f.done() };
    let id = id_of(&d);
    plant_stopped(lab, &json!({ "_id": id, "state": { "id": id, "copyId": d["state"]["copyId"], "readerId": d["state"]["readerId"] } }))?;
    lab.start("worker").await?;
    lab.ready().await?;
    if renew(lab, &mut f, &id, 3).await {
        let e = lab.wait_events("loan-renewed", &id, 1, 60).await?;
        let at = e.first().map(StoredEvent::position).unwrap_or(-1);
        let d = lab.wait_doc(PM, &id, 60, |d| d["position"].as_i64() == Some(at)).await;
        f.eq("position after the renewal", json!(at), &d["position"]);
        f.want(d["timers"].get("remind").is_some(), "timers after the renewal", "an armed `remind`", &d["timers"]);
        let p = instance_problems(&d, true);
        f.want(p.is_empty(), "the record after the renewal", "what an event step writes (section 8)", format!("{}: {d}", p.join("; ")));
    }
    halts(lab, &mut f).await;
    f.done()
}

// blueprint-test: S7.older-record-without-next-due-fires
pub async fn older_record_fires(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(mut d) = watched_loan(lab, &mut f).await else { return f.done() };
    let id = id_of(&d);
    d["timers"] = json!({ "remind": { "armingId": "a1", "due": LONG_AGO } });
    d.as_object_mut().map(|o| o.remove("nextDue"));
    plant_stopped(lab, &d)?;
    lab.start("worker").await?;
    let n = lab.wait_events("borrower-reminded", &id, 1, 60).await?.len();
    f.same("borrower-reminded events within 60 s of the start of the worker", 1, n);
    tokio::time::sleep(Duration::from_secs(3)).await;
    f.same("borrower-reminded events 3 s later", 1, lab.events_of("borrower-reminded", &id).await?.len());
    let d = lab.wait_doc(PM, &id, 60, |d| d["timers"].get("remind").is_none()).await;
    f.want(d["timers"].get("remind").is_none(), "timers", "no `remind`", &d["timers"]);
    f.done()
}

// blueprint-test: S3-process.restart-fires-timers-and-sends-what-is-owed
pub async fn restart_sends_owed(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(d) = watched_loan(lab, &mut f).await else { return f.done() };
    let id = id_of(&d);
    plant_stopped(lab, &with(&d, json!({ "timers": { "remind": { "armingId": "a1", "due": LONG_AGO } }, "nextDue": LONG_AGO, "outbox": [owed_fine(&d, 1, 200)] })))?;
    lab.start("worker").await?;
    lab.until(60, async || (!fines(lab, &id).await.ok()?.is_empty() && !lab.events_of("borrower-reminded", &id).await.ok()?.is_empty()).then_some(())).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    f.same("fines charged by the owed command", vec![200], fines(lab, &id).await?);
    f.same("borrower-reminded events of the due timer", 1, lab.events_of("borrower-reminded", &id).await?.len());
    halts(lab, &mut f).await;
    f.done()
}

/// Refuses every new `position` of one instance; a write of its failure counts passes.
fn refuse_step(doc: &Value) -> String {
    format!("{{$or: [{{_id: {{$ne: {}}}}}, {{position: {}}}]}}", doc["_id"], doc["position"])
}

// blueprint-test: R3-12.step-count-belongs-to-one-step
pub async fn count_of_one_step(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(d) = watched_loan(lab, &mut f).await else { return f.done() };
    let id = id_of(&d);
    plant_stopped(lab, &with(&d, json!({ "timers": {}, "nextDue": null, "stepFailures": 2, "failingStep": "timer:remind:a1" })))?;
    lab.start("worker").await?;
    lab.ready().await?;
    lab.validate(PM, Some(&refuse_step(&d)))?;
    let lift = lab.js_beside(&format!(
        "const t = Date.now(); let n = 0; print('watching'); while (Date.now() - t < 90000 && n < 2) {{ n = d.system.profile.countDocuments({{ns: 'app.{PM}', errCode: 121}}); sleep(20); }} \
         d.runCommand({{collMod: '{PM}', validator: {{}}}}); d.setProfilingLevel(0); print(n);"
    ))?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let renewed = renew(lab, &mut f, &id, 3).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    if renewed {
        let at = lab.wait_events("loan-renewed", &id, 1, 60).await?.first().map(StoredEvent::position).unwrap_or(-1);
        let s = seen.clone();
        lab.until(60, async || {
            if let Some(e) = halted_instance(&lab.cx, &id).await {
                s.lock().unwrap().push(e);
            }
            lab.doc(PM, &id).ok().filter(|d| d["position"].as_i64() == Some(at))
        })
        .await;
        let d = lab.doc(PM, &id)?;
        f.eq("position", json!(at), &d["position"]);
        f.want(d.get("stepFailures").is_none() && d.get("failingStep").is_none(), "the record afterwards", "no stepFailures and no failingStep", &d);
    }
    let out = lift.wait_with_output()?;
    f.note(format!("the store refused the step {} times", String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("")));
    lab.validate(PM, None)?;
    let listed = seen.lock().unwrap().first().cloned();
    f.want(listed.is_none(), "haltedProcesses in /health while the step failed twice", "never this instance", listed.unwrap_or(Value::Null));
    let o = lab.ops(&["status"]);
    f.same("exit code of `ops status`", 0, o.code);
    f.done()
}

// blueprint-test: R3-12.third-failure-of-one-step-halts
pub async fn third_failure_of_a_step(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(d) = watched_loan(lab, &mut f).await else { return f.done() };
    let id = id_of(&d);
    lab.stop("worker")?;
    if !renew(lab, &mut f, &id, 3).await {
        lab.spoiled();
        return f.done();
    }
    let event = lab.wait_events("loan-renewed", &id, 1, 60).await?.first().map(|e| e.id.clone()).unwrap_or_default();
    lab.put(PM, &[with(&d, json!({ "timers": {}, "nextDue": null, "stepFailures": 2, "failingStep": format!("event:{event}") }))])?;
    lab.validate(PM, Some(&refuse_step(&d)))?;
    lab.start("worker").await?;
    let h = lab.until(90, async || halted_instance(&lab.cx, &id).await).await.unwrap_or(Value::Null);
    f.eq("attempts of the instance in /health", json!(3), &h["attempts"]);
    f.eq("its event", json!(event), &h["event"]["id"]);
    f.same("runs of the event after the start", 1, lab.refused(PM, &id)?);
    lab.validate(PM, None)?;
    lab.spoiled();
    f.done()
}

/// A paid trial that ended, judged by several ids: `{started, moved: [ms], plan, doc, later}`.
async fn paid_trial(lab: &Lab<'_>) -> Result<Value> {
    if let Some(v) = lab.recall("paid trial") {
        return Ok(v);
    }
    lab.shared().await?;
    let a = lab.post("billing/start-trial", json!({ "plan": "pro", "paid": true })).await;
    if !a.ok() {
        bail!("start-trial answered {}", a.show());
    }
    let id = a.id();
    let start = lab.wait_events("trial-started", &id, 1, 60).await?.first().map(StoredEvent::millis).unwrap_or(0);
    lab.wait_events("moved-to-free-plan", &id, 1, 60).await?;
    lab.wait_doc("pm_trial_expiry", &id, 60, |d| d["outbox"] == json!([]) && d["retired"] == true).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let moved = lab.events_of("moved-to-free-plan", &id).await?;
    Ok(lab.record(
        "paid trial",
        json!({ "after": moved.iter().map(|e| e.millis() - start).collect::<Vec<_>>(), "plans": moved.iter().map(|e| e.payload["plan"].clone()).collect::<Vec<_>>(), "doc": lab.doc("pm_trial_expiry", &id)? }),
    ))
}

// blueprint-test: P0006-7.timer-fires-once-and-the-instance-retires
pub async fn fires_once(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let t = paid_trial(lab).await?;
    let after: Vec<i64> = t["after"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
    f.want(after.len() == 1 && after[0] >= 3000, "moved-to-free-plan events, in ms after trial-started", "exactly one, not before 3000", format!("{after:?}"));
    f.eq("retired", json!(true), &t["doc"]["retired"]);
    f.eq("timers", json!({}), &t["doc"]["timers"]);
    f.eq("outbox", json!([]), &t["doc"]["outbox"]);
    f.done()
}

// blueprint-test: S4.timer-fires-when-it-is-due
pub async fn fires_when_due(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let mut after = vec![paid_trial(lab).await?["after"][0].as_i64().unwrap_or(0)];
    // A busy machine may hold up one timer; a worker that waits for something else holds up each.
    while after.len() < 4 && after.iter().all(|ms| *ms > 4000) {
        let a = lab.post("billing/start-trial", json!({ "plan": "pro", "paid": true })).await;
        if !f.setup("start-trial", &a) {
            return f.done();
        }
        let start = lab.wait_events("trial-started", &a.id(), 1, 60).await?.first().map(StoredEvent::millis).unwrap_or(0);
        after.push(lab.wait_events("moved-to-free-plan", &a.id(), 1, 60).await?.first().map_or(0, |e| e.millis() - start));
    }
    let good = after.iter().all(|ms| *ms >= 3000) && after.iter().any(|ms| *ms <= 4000);
    f.want(good, "moved-to-free-plan, in ms after trial-started", "never before 3000, and between 3000 and 4000 at least once in four trials", format!("{after:?}"));
    f.done()
}

// blueprint-test: P0006.absent-field-takes-its-schema-default
pub async fn schema_default(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let t = paid_trial(lab).await?;
    f.eq("plan of moved-to-free-plan", json!("free"), &t["plans"][0]);
    f.done()
}

// blueprint-test: P1002-6.outbox-waits-for-the-store
pub async fn outbox_waits(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let a = lab.post("billing/start-trial", json!({ "plan": "pro", "paid": true })).await;
    if !f.setup("start-trial", &a) {
        return f.done();
    }
    let id = a.id();
    let Some(started) = lab.wait_events("trial-started", &id, 1, 60).await?.into_iter().next() else { bail!("start-trial stored no event") };
    let d = lab.wait_doc("pm_trial_expiry", &id, 60, |d| d["timers"].get("trial-end").is_some()).await;
    let es = lab.event_store()?.name;
    docker(&["kill", &lab.c(&es)?])?;
    if d["timers"].get("trial-end").is_none() {
        f.want(false, "setup: the instance before the trial ends", "an armed `trial-end`", &d);
        return f.done();
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    let d = lab.doc("pm_trial_expiry", &id)?;
    f.want(d["timers"].get("trial-end").is_some() && d["outbox"] == json!([]) && d["halted"].is_null(), "the instance whose timer came due while the event store is down", "`trial-end` still armed, nothing owed, not halted", &d);
    // A command that was owed when the store went away, in place of the timer.
    let ty = format!("{}.move-to-free-plan", started.ty.rsplit_once('.').map_or("", |t| t.0));
    let command = json!({ "id": format!("trial-expiry:{id}:1:0"), "command": "move-to-free-plan", "type": ty, "data": { "id": id, "plan": "free" } });
    lab.put("pm_trial_expiry", &[with(&d, json!({ "timers": {}, "nextDue": null, "outbox": [command] }))])?;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let d = lab.doc("pm_trial_expiry", &id)?;
    f.want(d["outbox"].as_array().is_some_and(|o| o.len() == 1) && d["halted"].is_null(), "the instance that owes a command, 8 s later", "the same owed command, not halted", &d);
    lab.start(&es).await?;
    lab.wait_events("moved-to-free-plan", &id, 1, 90).await?;
    let d = lab.wait_doc("pm_trial_expiry", &id, 60, |d| d["outbox"] == json!([])).await;
    f.eq("its outbox after the outage", json!([]), &d["outbox"]);
    f.same("moved-to-free-plan events after the outage", 1, lab.events_of("moved-to-free-plan", &id).await?.len());
    halts(lab, &mut f).await;
    f.done()
}

// blueprint-test: P0006-4.first-deployment-ignores-history
pub async fn ignores_history(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let a = lab.post("billing/start-trial", json!({ "plan": "pro", "paid": true })).await;
    if !f.setup("start-trial", &a) {
        return f.done();
    }
    let like = lab.wait_events("trial-started", &a.id(), 1, 60).await?.into_iter().next().ok_or_else(|| anyhow!("no trial-started event stored"))?;
    lab.stores_only().await?;
    lab.up(&["api"]).await?;
    // The api makes the PostgreSQL schema.
    if lab.until(60, async || lab.events().await.ok()).await.is_none() {
        lab.events().await.context("60 s after the api started")?;
    }
    let old = format!("old-{}", lab.tag());
    lab.plant_event(&like, &old, json!({ "id": old, "plan": "pro", "paid": true })).await?;
    // The api may have stored start positions already; the old trial is older than the app.
    docker(&["kill", &lab.c("api")?])?;
    lab.js("d.dropDatabase(); print('{}')")?;
    tokio::time::sleep(Duration::from_secs(5)).await;
    lab.up(&["worker", "api"]).await?;
    lab.ready().await?;
    let new = lab.until(60, async || Some(lab.post("billing/start-trial", json!({ "plan": "pro", "paid": true })).await).filter(|a| a.ok())).await;
    let Some(new) = new else {
        f.want(false, "a new trial after the worker started", "200 within 60 s", "none");
        return f.done();
    };
    let n = lab.wait_events("moved-to-free-plan", &new.id(), 1, 60).await?.len();
    f.same("moved-to-free-plan events of the new trial", 1, n);
    f.want(!lab.doc("pm_trial_expiry", &new.id())?.is_null(), "the instance of the new trial", "a record", "none");
    f.same("moved-to-free-plan events of the old trial", 0, lab.events_of("moved-to-free-plan", &old).await?.len());
    f.eq("the instance of the old trial", Value::Null, &lab.doc("pm_trial_expiry", &old)?);
    f.done()
}

// blueprint-test: R7-10.first-accepted-command-has-its-reactions
pub async fn first_accepted(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    lab.stores_only().await?;
    let start = Instant::now();
    let mut worker = false;
    // Compose itself holds the api back here, so it must not be started around that order.
    if super::shape::compose_file(lab, false)?["services"]["api"]["depends_on"].get("worker").is_some() {
        f.note("the compose file starts the api after the worker");
        tokio::time::sleep(Duration::from_secs(10)).await;
        stack::compose(lab.cx.st, &["up", "-d"], false)?;
        worker = true;
    } else {
        lab.up(&["api"]).await?;
    }
    let first = loop {
        if !worker && start.elapsed() >= Duration::from_secs(10) {
            lab.up(&["worker"]).await?;
            worker = true;
        }
        let a = lab.request("POST", "billing/start-trial", &[], Some("{\"plan\":\"pro\",\"paid\":true}"), Duration::from_secs(5)).await;
        if a.ok() {
            break a;
        }
        if start.elapsed() > Duration::from_secs(120) {
            f.want(false, "start-trial every 200 ms", "200 within 120 s", a.show());
            return f.done();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    f.note(format!("the first 200 came {:.1} s after the start, the worker {}", start.elapsed().as_secs_f64(), if worker { "was started" } else { "was not started yet" }));
    if !worker {
        tokio::time::sleep(Duration::from_secs(10).saturating_sub(start.elapsed())).await;
        lab.up(&["worker"]).await?;
    }
    lab.wait_events("moved-to-free-plan", &first.id(), 1, 60).await?;
    f.same("moved-to-free-plan events of the first accepted trial after 30 s", 1, lab.events_of("moved-to-free-plan", &first.id()).await?.len());
    f.same("trial-started events", 1, lab.events().await?.iter().filter(|e| e.is("trial-started")).count());
    f.done()
}
