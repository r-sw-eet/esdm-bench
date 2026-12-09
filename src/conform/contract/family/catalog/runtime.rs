//! The runtime contract (1002): races, refusals, cursors, outages and the health surface.

use super::super::*;
use super::lab::{self, Ans, Found, Lab, StoredEvent};
use super::operations::unavailable;
use super::process::{self, FAR, FAR_DUE, PM};

fn unknown_text(command: &str) -> String {
    format!("{command} is not allowed while \"undefined\"")
}

// blueprint-test: P1002-8.mutate-on-an-unknown-id-is-refused
pub async fn unknown_id(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    let (path, command, body) = if lab.cx.app == "todo" { ("tasks/rename-task", "rename-task", json!({ "id": "gone", "title": "x" })) } else { ("identity/remove-user", "remove-user", json!({ "id": "gone" })) };
    let a = lab.post(path, body).await;
    f.want(a.status == 409 && a.code() == "ILLEGAL_TRANSITION" && a.message() == unknown_text(command), &format!("POST /{path} with the id gone"), &format!("409 ILLEGAL_TRANSITION `{}`", unknown_text(command)), a.show());
    f.same("stored events", before, lab.events().await?.len());
    f.done()
}

// blueprint-test: R7-4.nul-in-a-text-is-invalid-input
pub async fn nul_in_a_text(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let before = lab.events().await?.len();
    let body = |name: &str, code: &str| json!({ "slug": format!("nul-{}", lab.tag()), "name": name, "district": "ML", "branchCodes": [code], "listedOn": "2026-03-01" });
    for (what, b) in [("in the name", body("Nu\u{0}ll", "A")), ("in a text of branchCodes", body("Null", "A\u{0}B"))] {
        f.refusal(&format!("list-company with U+0000 {what}"), &lab.post("listing/list-company", b).await, 400, "INVALID_INPUT", "INVALID_INPUT");
    }
    f.same("stored events", before, lab.events().await?.len());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let bad: Vec<Value> = lab.all_running(60).await.into_iter().filter(|e| e["state"] != "running").collect();
    f.want(bad.is_empty(), "subscriptions afterwards", "all running", json!(bad));
    f.done()
}

/// The raw numbers written after `"amount":` in a JSON text.
fn amounts(raw: &str) -> Vec<String> {
    raw.split("\"amount\"").skip(1).map(|r| r.trim_start().trim_start_matches(':').trim_start().chars().take_while(|c| !",}] \n\r".contains(*c)).collect()).collect()
}

// blueprint-test: R7-4.whole-number-has-no-fraction
pub async fn whole_number(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(loan) = process::open_loan(lab, &mut f, FAR).await else { return f.done() };
    let reader = format!("reader-{}", lab.tag());
    let raw = format!("{{\"loanId\":\"{loan}\",\"readerId\":\"{reader}\",\"amount\":250.0}}");
    let a = lab.request("POST", "fines/charge-fine", &[], Some(&raw), Duration::from_secs(20)).await;
    f.want(a.ok(), "charge-fine with the amount 250.0", "200", a.show());
    if a.ok() {
        lab.row(&format!("fines/list-fines?readerId={reader}"), &a.id(), 60).await;
        for path in ["_dev/events".to_string(), format!("fines/list-fines?readerId={reader}")] {
            let seen = amounts(&lab.get(&path).await.raw);
            f.want(seen.contains(&"250".to_string()) && !seen.iter().any(|x| x.starts_with("250.")), &format!("the amount in the raw text of /{path}"), "250", format!("{seen:?}"));
        }
    }
    f.done()
}

/// A reader with a card: the state `active`.
pub async fn active_reader(lab: &Lab<'_>, f: &mut Found) -> Option<String> {
    let t = lab.tag();
    let a = lab.post("members/register-reader", json!({ "name": format!("Leser {t}"), "email": format!("{t}@example.org") })).await;
    if !f.setup("register-reader", &a) {
        return None;
    }
    let card = lab.post("members/issue-card", json!({ "id": a.id(), "cardNumber": t, "validUntil": "2030-12-31" })).await;
    f.setup("issue-card", &card).then(|| a.id())
}

pub async fn charge(lab: &Lab<'_>, f: &mut Found, reader: &str) -> Option<String> {
    let a = lab.post("fines/charge-fine", json!({ "readerId": reader, "loanId": format!("loan-{}", lab.tag()), "amount": 200 })).await;
    f.setup("charge-fine", &a).then(|| a.id())
}

// blueprint-test: P0005.mapping-reaches-the-command
pub async fn mapping(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(r) = active_reader(lab, &mut f).await else { return f.done() };
    if charge(lab, &mut f, &r).await.is_some() {
        let e = lab.wait_events("reader-blocked", &r, 1, 60).await?;
        f.same("reader-blocked events on the reader", 1, e.len());
        f.eq("its reason", json!("unpaid fee"), &e.first().map(|e| e.payload["reason"].clone()).unwrap_or(Value::Null));
    }
    f.done()
}

// blueprint-test: P1002-6.domain-refusal-is-final
pub async fn refusal_is_final(lab: &Lab<'_>) -> Result<Outcome> {
    const POLICY: &str = "policy_block_on_fee_1";
    lab.shared().await?;
    let mut f = Found::default();
    let Some(r) = active_reader(lab, &mut f).await else { return f.done() };
    charge(lab, &mut f, &r).await;
    if lab.wait_events("reader-blocked", &r, 1, 60).await?.len() != 1 {
        f.want(false, "setup: the first fine", "blocks the reader", "no reader-blocked event within 60 s");
        return f.done();
    }
    let Some(fine) = charge(lab, &mut f, &r).await else { return f.done() };
    let at = lab.wait_events("fine-charged", &fine, 1, 60).await?.first().map(StoredEvent::position).unwrap_or(i64::MAX);
    let seen = Arc::new(Mutex::new(BTreeSet::new()));
    let s = seen.clone();
    let passed = lab
        .until(60, async || {
            let e = lab.sub(POLICY).await;
            s.lock().unwrap().insert(format!("{} with attempts {}", e["state"].as_str().unwrap_or("missing"), e.get("attempts").unwrap_or(&json!(0))));
            lab.cursor(POLICY).ok().flatten().filter(|p| *p >= at)
        })
        .await;
    f.want(passed.is_some(), &format!("the cursor of {POLICY}"), &format!("at or after {at} within 60 s"), format!("{:?}", lab.cursor(POLICY)?));
    let seen = seen.lock().unwrap().clone();
    f.want(seen.iter().all(|s| s == "running with attempts 0"), &format!("states of {POLICY} while it handled the fine"), "running with attempts 0", format!("{seen:?}"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    f.same("reader-blocked events", 1, lab.events_of("reader-blocked", &r).await?.len());
    f.note("one send is seen only as: no `retrying` state and the cursor behind the event");
    f.done()
}

// blueprint-test: S3-reaction.causation-cannot-come-from-http
pub async fn causation_from_http(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(r) = active_reader(lab, &mut f).await else { return f.done() };
    charge(lab, &mut f, &r).await;
    let reaction = lab.wait_events("reader-blocked", &r, 1, 60).await?;
    f.want(reaction.first().is_some_and(|e| e.causation.is_some()), "the event of a reaction", "a causation id", reaction.first().map(|e| e.raw.to_string()).unwrap_or("no event".into()));
    let forged = "policy_block_on_fee_1:1:0";
    let names = ["causationId", "causation_id", "causationid", "causation"];
    let mut body = json!({ "name": "HTTP", "email": format!("{}@example.org", lab.tag()), "nimbusMeta": { "causationid": forged }, "metadata": { "causationid": forged } });
    names.iter().for_each(|n| body[n] = json!(forged));
    let headers = [("x-causation-id", forged), ("causation-id", forged), ("causationid", forged), ("ce-causationid", forged), ("idempotency-key", forged)];
    let a = lab.request("POST", "members/register-reader", &headers, Some(&body.to_string()), Duration::from_secs(20)).await;
    f.want(a.ok(), "register-reader with a forged causation id", "200", a.show());
    if a.ok() {
        let e = lab.wait_events("reader-registered", &a.id(), 1, 60).await?;
        f.want(e.first().is_some_and(|e| e.causation.is_none() && !e.raw.to_string().contains(forged)), "its event", "no causation id and none of the forged fields", e.first().map(|e| e.raw.to_string()).unwrap_or("none".into()));
    }
    f.done()
}

// blueprint-test: P1002-5.racing-check-outs-one-wins
pub async fn racing_check_outs(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let c = lab.post("circulation/add-copy", copy_body(&lab.tag(), 1)).await;
    if f.setup("add-copy", &c) {
        let l = lab.at_once((0..16).map(|i| ("circulation/check-out-copy".to_string(), json!({ "id": c.id(), "readerId": format!("r{i}"), "email": format!("r{i}@example.org"), "dueAt": FAR_DUE, "remindAt": FAR }))).collect()).await;
        let lost = |a: &Ans| a.status == 409 && ["ILLEGAL_TRANSITION", "CONCURRENCY_CONFLICT"].contains(&a.code());
        let codes: Vec<String> = l.iter().map(|a| format!("{} {}", a.status, a.code())).collect();
        f.want(l.iter().filter(|a| a.ok()).count() == 1 && l.iter().all(|a| a.ok() || lost(a)), "16 check-outs of one copy at once", "one 200, 15 x 409 ILLEGAL_TRANSITION or CONCURRENCY_CONFLICT", codes.join(", "));
        f.same("copy-checked-out events", 1, lab.events_of("copy-checked-out", &c.id()).await?.len());
    }
    f.done()
}

// blueprint-test: P1002-4.second-create-is-not-pristine
pub async fn not_pristine(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let id = format!("c{}", lab.tag());
    let l = lab.at_once((0..8).map(|_| ("listing/list-company".to_string(), json!({ "id": id, "name": "Firma", "email": "f@example.org" }))).collect()).await;
    let stored = lab.events_of("listed", &id).await?;
    f.same("listed events", 1, stored.len());
    let message = format!("Subject {} already has events", stored.first().map(|e| e.subject.as_str()).unwrap_or(""));
    let lost = l.iter().filter(|a| a.status == 409 && a.message() == message && a.body["details"] == json!({ "errorCode": "SUBJECT_NOT_PRISTINE" })).count();
    f.want(l.iter().filter(|a| a.ok()).count() == 1 && lost == 7, "8 creates with one id at once", &format!("one 200 and seven 409 `{message}` with details {{errorCode: SUBJECT_NOT_PRISTINE}}"), l.iter().map(Ans::show).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(" | "));
    f.done()
}

// blueprint-test: P1002-7.restart-resumes-from-the-cursor
pub async fn resumes_from_the_cursor(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let mut ids = Vec::new();
    for i in 1..=5 {
        let a = lab.post("tasks/add-task", json!({ "title": format!("Neustart {i}") })).await;
        f.setup("add-task", &a);
        ids.push(a.id());
    }
    for id in &ids {
        f.want(lab.row("tasks/list-tasks", id, 60).await.is_some(), "setup: the list", &format!("a row of {id}"), "none");
    }
    let last = lab.wait_events("task-added", &ids[4], 1, 60).await?.first().map(StoredEvent::position).unwrap_or(0);
    lab.until(60, async || lab.cursor("tasks_1").ok().flatten().filter(|p| *p >= last)).await;
    lab.js(&format!("print(JSON.stringify(d.rm_tasks.deleteOne({{$or: [{{id: {0}}}, {{_id: {0}}}]}})))", json!(ids[0])))?;
    lab.restart(&["worker"]).await?;
    let six = lab.post("tasks/add-task", json!({ "title": "Neustart 6" })).await;
    f.setup("add-task", &six);
    f.want(lab.row("tasks/list-tasks", &six.id(), 60).await.is_some(), "the sixth task after the restart", "a row", "none");
    let first = all_rows(&lab.cx, "tasks/list-tasks").await.into_iter().find(|r| r["id"] == ids[0].as_str());
    f.want(first.is_none(), "the first task, whose row was deleted by hand", "no row", first.unwrap_or(Value::Null));
    f.done()
}

// blueprint-test: P1002-10.feed-outage-shows-retrying
pub async fn feed_outage_shows(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let ids: Vec<String> = lab.subs().await.iter().map(sid).collect();
    let mut cursors = BTreeMap::new();
    for id in &ids {
        cursors.insert(id.clone(), lab.cursor(id)?.filter(|p| *p >= 0 && !(lab.is_pg() && *p == 0)).map(|p| p.to_string()).unwrap_or("start".into()));
    }
    let es = lab.event_store()?.name;
    lab.stop(&es)?;
    let want = |e: &Value| json!({ "id": cursors.get(&sid(e)).cloned().unwrap_or_default(), "type": "read-after" });
    let good = |e: &Value| e["state"] == "retrying" && e["attempts"] == 0 && e["event"] == want(e);
    let list = match lab.until(60, async || Some(lab.subs().await).filter(|l| !l.is_empty() && l.iter().all(good))).await {
        Some(l) => l,
        None => lab.subs().await,
    };
    f.same("subscriptions listed during the outage", ids.len(), list.len());
    for e in &list {
        f.want(good(e), &format!("{} up to 60 s after the event store stopped", sid(e)), &format!("retrying, attempts 0, event {}", want(e)), e);
    }
    f.same("status of /health during the outage", 200, lab.health().await.status);
    lab.start(&es).await?;
    let after = lab.all_running(60).await;
    f.want(!after.is_empty() && after.iter().all(|e| e["state"] == "running"), "subscriptions after the outage", "all running within 60 s", json!(after));
    let a = lab.until(60, async || Some(lab.post("tasks/add-task", json!({ "title": "danach" })).await).filter(|a| a.ok())).await;
    f.want(a.is_some(), "add-task after the outage", "200 within 60 s", "none");
    if let Some(a) = a {
        f.want(lab.row("tasks/list-tasks", &a.id(), 60).await.is_some(), "its row", "in the list within 60 s", "none");
    }
    f.done()
}

// blueprint-test: P1002-10.quiet-feed-shows-running-again
pub async fn quiet_feed(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    lab.stores_only().await?;
    let es = lab.event_store()?.name;
    let deny = lab.refuse_as(&es);
    lab.stop(&es)?;
    let deny = deny?;
    lab.up(&["worker", "api"]).await?;
    tokio::time::sleep(Duration::from_secs(10)).await;
    lab.accept_again(&es, &deny).await?;
    let up = Instant::now();
    // The pause before the next try and the time a quiet stream has to stay open (STALL_MS) come on top of each other.
    let all = lab.until(90, async || Some(lab.subs().await).filter(|l| l.len() == 2 && l.iter().all(|e| e["state"] == "running"))).await;
    let secs = up.elapsed().as_secs_f64();
    let last = match &all {
        Some(_) => format!("after {secs:.1} s"),
        None => json!(lab.subs().await).to_string(),
    };
    f.want(all.is_some(), "both subscriptions once the event store is up, without an event", "running within 90 s", last);
    f.note(format!("running {secs:.1} s after the event store was up"));
    f.same("stored events", 0, lab.events().await?.len());
    f.done()
}

// blueprint-test: S2-errors.store-outage-answers-503
pub async fn outage_503(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let refused = |f: &mut Found, what: &str, a: &Ans| f.want(a.status == 503 && a.body == unavailable(), what, &format!("503 {}", unavailable()), a.show());
    let (es, rs) = (lab.event_store()?.name, lab.read_store()?.name);
    let add = || lab.request("POST", "tasks/add-task", &[], Some("{\"title\":\"Ausfall\"}"), Duration::from_secs(60));
    let list = || lab.request("GET", "tasks/list-tasks", &[], None, Duration::from_secs(60));
    // A request that does not need the stopped store may be answered; it must not fail in another way.
    let spared = |f: &mut Found, what: &str, a: &Ans| {
        if !a.ok() {
            refused(f, what, a);
        }
    };
    lab.stop(&es)?;
    let (a, l) = (add().await, list().await);
    refused(&mut f, "add-task without the event store", &a);
    spared(&mut f, "list-tasks without the event store", &l);
    lab.start(&es).await?;
    lab.all_running(60).await;
    lab.stop(&rs)?;
    let (l, a) = (list().await, add().await);
    refused(&mut f, "list-tasks without the read store", &l);
    spared(&mut f, "add-task without the read store", &a);
    lab.start(&rs).await?;
    lab.all_running(60).await;
    f.done()
}

/// Moves every time in the status document of `tasks_1` to `ms` before now, in the form it has.
fn shift_since(lab: &Lab<'_>, ms: i64) -> Result<Value> {
    lab.js(&format!(
        "const t = new Date(Date.now() - {ms}); const x = d.subscriptions.findOne({{_id: 'tasks_1'}}); \
         for (const k of Object.keys(x)) {{ if (x[k] instanceof Date) x[k] = t; else if (typeof x[k] === 'string' && /^\\d{{4}}-\\d\\d-\\d\\dT/.test(x[k])) x[k] = t.toISOString(); }} \
         d.subscriptions.replaceOne({{_id: 'tasks_1'}}, x); print(EJSON.stringify(x))"
    ))
}

// blueprint-test: P1002-3.retrying-over-5-minutes-is-degraded
pub async fn degraded(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let es = lab.event_store()?.name;
    lab.stop(&es)?;
    let r = lab.wait_state("tasks_1", "retrying", 60).await;
    docker(&["kill", &lab.c("worker")?])?;
    lab.start(&es).await?;
    if r["state"] != "retrying" {
        lab.spoiled();
        f.want(false, "setup: tasks_1 while the event store is down", "retrying", &r);
        return f.done();
    }
    for (minutes, status, code) in [(6, "DEGRADED", 1), (1, "OK", 0)] {
        shift_since(lab, minutes * 60_000)?;
        // The worker is stopped for the whole check: only its feed is to look degraded.
        let beat = || lab.js("d.heartbeats.updateMany({}, {$set: {at: new Date()}}); print('{}')");
        beat()?;
        let h = lab.health().await;
        let what = format!("retrying since {minutes} min");
        f.eq(&format!("{what}: status.subscriptions in /health"), json!(status), &h.body["status"]["subscriptions"]);
        let l = h.body["degraded"].as_array().cloned().unwrap_or_default();
        if minutes == 6 {
            f.want(l.len() == 1 && l[0]["id"] == "tasks_1" && degraded_entry(&l[0]).is_ok() && l[0].as_object().is_some_and(|o| o.len() == 3), &format!("{what}: degraded in /health"), "one entry {id: tasks_1, since, error}", json!(l));
        } else {
            f.eq(&format!("{what}: degraded in /health"), json!([]), &h.body["degraded"]);
        }
        beat()?;
        let (got, _, log) = lab.ops_alone(&["status"]).await?;
        f.want(got == code, &format!("{what}: exit code of `ops status`"), &code.to_string(), format!("{got}: {}", brief(&log, 300)));
    }
    lab.start("worker").await?;
    lab.all_running(60).await;
    f.done()
}

fn halted_doc(id: &str) -> Value {
    json!({ "_id": id, "state": { "id": id, "copyId": "c1", "readerId": "r1", "returned": false }, "position": 1, "retired": false, "retiredAt": null, "timers": {}, "nextDue": null, "outbox": [],
        "halted": { "error": "x", "command": null, "event": { "id": "1", "type": "library.loan.loan-renewed" }, "attempts": 3, "since": "2026-01-01T00:00:00.000Z" } })
}

// blueprint-test: P1002-3.health-bodies-have-the-exact-shape
pub async fn health_bodies(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let look = async |f: &mut Found, when: &str, halted: bool| {
        let h = lab.health().await;
        f.same(&format!("{when}: status of /health"), 200, h.status);
        let want = |k: &str| if halted && (k == "subscriptions" || k == "processes") { "HALTED" } else { "OK" };
        let status: Value = ["httpApi", "eventStore", "readStore", "subscriptions", "processes", "worker"].iter().map(|k| (k.to_string(), json!(want(k)))).collect::<serde_json::Map<_, _>>().into();
        let stated: Value = status.as_object().into_iter().flatten().filter_map(|(k, _)| Some((k.clone(), h.body["status"].get(k)?.clone()))).collect::<serde_json::Map<_, _>>().into();
        f.eq(&format!("{when}: status in /health"), status, &stated);
        let p = d10_problems(&h.body);
        f.want(p.is_empty(), &format!("{when}: the lists of /health"), "the entry shapes of 1002 section 3", p.join("; "));
        for (k, n) in [("haltedSubscriptions", halted as usize), ("haltedProcesses", halted as usize), ("degraded", 0)] {
            f.same(&format!("{when}: entries of {k}"), Some(n), h.body[k].as_array().map(Vec::len));
        }
        let s = lab.get("health/subscriptions").await;
        f.same(&format!("{when}: status of /health/subscriptions"), 200, s.status);
        for e in s.body["subscriptions"].as_array().into_iter().flatten() {
            if let Err(x) = subscription_shape(e) {
                f.want(false, &format!("{when}: an entry of /health/subscriptions"), "the shape of 1002 section 3", format!("{x}: {e}"));
            }
        }
        f.same(&format!("{when}: subscriptions listed"), 11, s.body["subscriptions"].as_array().map_or(0, Vec::len));
    };
    look(&mut f, "healthy", false).await;
    lab.put(PM, &[halted_doc("h1")])?;
    let token = format!("gift{}", lab.tag());
    lab.validate("rm_titles", Some(&format!("{{title: {{$ne: 'Vertrag {token} Band 1'}}}}")))?;
    f.setup("catalog-title", &lab.post("cataloging/catalog-title", title_body(&token, 1)).await);
    let t = lab.wait_state("titles_1", "halted", 60).await;
    f.want(t["state"] == "halted", "setup: titles_1", "halted", &t);
    look(&mut f, "with one halted instance and one halted subscription", true).await;
    lab.validate("rm_titles", None)?;
    lab.js(&format!("print(JSON.stringify(d.{PM}.deleteOne({{_id: 'h1'}})))"))?;
    lab.ops(&["retry", "titles_1"]);
    lab.wait_state("titles_1", "running", 60).await;
    f.done()
}

// blueprint-test: P1002-3.health-lists-100-halted-instances
pub async fn hundred_halted(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let ids: Vec<String> = (0..=100).map(|i| format!("h{i:03}")).collect();
    lab.put(PM, &ids.iter().map(|i| halted_doc(i)).collect::<Vec<_>>())?;
    let h = lab.health().await;
    f.same("instances in /health", ids[..100].to_vec(), ids_in(&h.body, "haltedProcesses", "instance"));
    let o = lab.ops(&["status"]);
    f.same("exit code of `ops status`", 1, o.code);
    let listed: BTreeSet<String> = ids_in(&o.json.unwrap_or(Value::Null), "haltedProcesses", "instance").into_iter().collect();
    f.same("instances in `ops status`", ids.iter().cloned().collect::<BTreeSet<_>>(), listed);
    lab.js(&format!("print(JSON.stringify(d.{PM}.deleteMany({{_id: /^h\\d\\d\\d$/}})))"))?;
    f.done()
}

// blueprint-test: S3-app.health-answers-while-stores-hang
pub async fn stores_hang(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let stores = [lab.c(&lab.event_store()?.name)?, lab.c(&lab.read_store()?.name)?];
    // A paused container takes connections and never answers.
    for c in &stores {
        docker(&["pause", c])?;
    }
    let mut seen = Vec::new();
    for path in ["health", "health/subscriptions"] {
        // A busy machine may hold up one answer, not three.
        let mut best = None;
        for _ in 0..3 {
            let a = lab.request("GET", path, &[], None, Duration::from_secs(20)).await;
            let secs = a.secs;
            if best.as_ref().is_none_or(|(_, s)| secs < *s) {
                best = Some((a, secs));
            }
            if secs <= 3.0 {
                break;
            }
        }
        seen.extend(best);
    }
    for c in &stores {
        docker(&["unpause", c])?;
    }
    for ((_, secs), path) in seen.iter().zip(["/health", "/health/subscriptions"]) {
        f.want(*secs <= 3.0, &format!("the answer of {path}"), "within 3 s, at least once in three", format!("after {secs:.1} s"));
    }
    let h = &seen[0].0;
    let bad = ["eventStore", "readStore", "subscriptions", "processes", "worker"].iter().all(|k| h.body["status"][k] == "ERROR");
    let empty = ["haltedSubscriptions", "haltedProcesses", "degraded"].iter().all(|k| h.body[k] == json!([]));
    f.want(h.status == 200 && bad && empty, "/health while both stores hang", "200 with eventStore, readStore, subscriptions, processes, worker ERROR and empty lists", h.show());
    let s = &seen[1].0;
    f.want(s.status == 503 && s.body == unavailable(), "/health/subscriptions while both stores hang", &format!("503 {}", unavailable()), s.show());
    lab.all_running(60).await;
    f.done()
}

// blueprint-test: R10-22.added-column-disturbs-no-running-app
pub async fn added_column(lab: &Lab<'_>) -> Result<Outcome> {
    lab.fresh().await?;
    let mut f = Found::default();
    let made = lab.at_once((0..60).map(|i| ("tasks/add-task".to_string(), json!({ "title": format!("Aufgabe {i}") }))).collect()).await;
    if !f.setup("add-task", made.iter().find(|a| !a.ok()).unwrap_or(&made[0])) {
        return f.done();
    }
    let ids: Vec<String> = made.iter().map(Ans::id).collect();
    let rename = |n: usize| ids.iter().map(|id| ("tasks/rename-task".to_string(), json!({ "id": id, "title": format!("Fassung {n} von {id}") }))).collect::<Vec<_>>();
    let refused = |l: &[Ans]| l.iter().filter(|a| !a.ok()).map(Ans::show).collect::<Vec<_>>();
    // Every connection of the pool has read the table before it changes.
    for n in 0..5 {
        let bad = refused(&lab.at_once(rename(n)).await);
        f.want(bad.is_empty(), "setup: 60 renames at once", "60 x 200", bad.join("; "));
    }
    let shows = async |n: usize| all_rows(&lab.cx, "tasks/list-tasks").await.iter().filter(|r| r["title"] == format!("Fassung {n} von {}", r["id"].as_str().unwrap_or(""))).count();
    lab.until(60, async || (shows(4).await == 60).then_some(())).await;
    let since = now_stamp();
    lab.sql("ALTER TABLE eventstore ADD COLUMN of_a_newer_release text")?;
    let bad = refused(&lab.at_once(rename(5)).await);
    f.want(bad.is_empty(), "60 renames at once after the table has one more column", "60 x 200", format!("{} refused: {}", bad.len(), bad.iter().take(3).cloned().collect::<Vec<_>>().join("; ")));
    let (start, mut attempts) = (Instant::now(), BTreeSet::new());
    let mut rows = 0;
    while rows < 60 && start.elapsed() < Duration::from_secs(60) {
        attempts.extend(lab.subs().await.iter().filter(|e| e["state"] != "running" || e.get("attempts").is_some_and(|a| *a != 0)).map(Value::to_string));
        rows = shows(5).await;
    }
    f.same("rows with the new title within 60 s", 60, rows);
    f.want(attempts.is_empty(), "the subscriptions meanwhile", "running with attempts 0", format!("{attempts:?}"));
    for role in ["api", "worker"] {
        let told: Vec<String> = lab::plain(&logs_since(&lab.c(role)?, &since)).lines().filter(|l| ["retry", "retries", "retried", "cached plan"].iter().any(|w| l.to_lowercase().contains(w))).take(3).map(|l| brief(l, 200)).collect();
        f.want(told.is_empty(), &format!("the log of the {role}"), "nothing about a retry", told.join("; "));
    }
    f.done()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_read_as_written() {
        assert_eq!(amounts("[{\"amount\": 250.0}, {\"amount\":250,\"x\":1}]"), vec!["250.0", "250"]);
    }
}
