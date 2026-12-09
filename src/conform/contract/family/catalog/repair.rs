//! Halts, durable counts and the repair CLI (1002 sections 2, 12, 13 and 15; R7-14).

use super::super::*;
use super::lab::{plain, Found, Lab, StoredEvent};
use super::process::{self, id_of, owed_fine, with, PM};

const ROWS: &str = "tasks/list-tasks";
const GOOD: &str = "danach";

/// `ops` in the running worker with its streams apart: (exit code, stdout, stderr).
fn raw_ops(lab: &Lab<'_>, args: &[&str]) -> Result<(i32, String, String)> {
    let a = stack::ops(lab.cx.st, args)?;
    Ok((a.code, a.stdout.trim().to_string(), a.stderr.trim().to_string()))
}

/// Runs `ops` and compares its exit code and the error it names.
fn expect(lab: &Lab<'_>, f: &mut Found, args: &[&str], code: i32, error: Option<&str>) -> Result<Value> {
    let (got, out, err) = raw_ops(lab, args)?;
    let j: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
    let named = error.is_none() || (j["error"].as_str() == error && j["message"].is_string());
    let want = format!("exit {code}{}", error.map(|e| format!(" and {{error: {e}, message}}")).unwrap_or_default());
    f.want(got == code && named, &format!("`ops {}`", args.join(" ")), &want, format!("exit {got}: {out} {err}"));
    Ok(j)
}

// ---------------------------------------------------------------- an event that breaks its schema

/// `tasks_1` halted at a planted `task-added` whose title is a number, followed by a good one of the same task.
async fn halted_tasks(lab: &Lab<'_>) -> Result<Value> {
    if lab.at("halted tasks") {
        if let Some(v) = lab.recall("halted tasks") {
            return Ok(v);
        }
    }
    lab.spoiled();
    lab.fresh().await?;
    let a = lab.post("tasks/add-task", json!({ "title": "vorher" })).await;
    let like = lab.wait_events("task-added", &a.id(), 1, 60).await?.into_iter().next().ok_or_else(|| anyhow!("add-task answered {} and stored no event", a.show()))?;
    lab.until(60, async || lab.cursor("tasks_1").ok().flatten().filter(|p| *p >= like.position())).await;
    lab.stop("worker")?;
    let planted = format!("planted-{}", lab.tag());
    let event = lab.plant_event(&like, &planted, json!({ "id": planted, "title": 7 })).await?;
    lab.plant_event(&like, &planted, json!({ "id": planted, "title": GOOD })).await?;
    lab.start("worker").await?;
    let h = lab.wait_state("tasks_1", "halted", 60).await;
    // The halt is stored first and logged after it.
    let worker = lab.c("worker")?;
    let lines = |log: String| plain(&log).lines().filter(|l| l.contains("ops retry tasks_1") || l.contains("ops skip tasks_1")).map(String::from).collect::<Vec<_>>();
    let named = lab.until(60, async || docker(&["logs", &worker]).ok().map(lines).filter(|l| !l.is_empty())).await.unwrap_or_default();
    let rows = all_rows(&lab.cx, ROWS).await;
    let v = json!({ "planted": planted, "event": event, "type": like.ty, "halt": h, "cursor": lab.cursor("tasks_1")?, "log": named, "row": rows.iter().find(|r| r["id"] == planted.as_str()) });
    lab.leave_at("halted tasks");
    Ok(lab.record("halted tasks", v))
}

// blueprint-test: P1002-2.third-failure-halts
pub async fn third_failure(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let s = halted_tasks(lab).await?;
    let h = &s["halt"];
    let want = json!({ "id": s["event"], "type": s["type"] });
    f.want(h["state"] == "halted" && h["attempts"] == 3 && h["event"] == want && h["error"].as_str().is_some_and(|e| !e.is_empty()), "tasks_1", &format!("halted with attempts 3, the event {want} and its error"), h);
    let at: i64 = s["event"].as_str().and_then(|e| e.parse().ok()).unwrap_or(-1);
    f.want(s["cursor"].as_i64().is_none_or(|c| c < at), "the cursor of tasks_1", &format!("before {at}"), &s["cursor"]);
    f.eq("the row of the task, whose second event is good", Value::Null, &s["row"]);
    f.want(s["log"].as_array().is_some_and(|l| !l.is_empty()), "the log", "a line that names `ops retry tasks_1` or `ops skip tasks_1`", "none");
    f.done()
}

// blueprint-test: P1002-2.halt-stops-one-subscription
pub async fn stops_one(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    halted_tasks(lab).await?;
    let a = lab.post("tasks/add-task", json!({ "title": "dritte" })).await;
    // A feed may read only the types its subscription takes, so the task is also deleted.
    if f.setup("add-task", &a) && f.setup("delete-task", &lab.post("tasks/delete-task", json!({ "id": a.id() })).await) {
        let at = lab.wait_events("task-deleted", &a.id(), 1, 60).await?.first().map(StoredEvent::position).unwrap_or(i64::MAX);
        let moved = lab.until(60, async || lab.cursor("deleted_tasks_1").ok().flatten().filter(|p| *p >= at)).await;
        f.want(moved.is_some(), "the cursor of deleted_tasks_1", &format!("at {at} within 60 s"), format!("{:?}", lab.cursor("deleted_tasks_1")?));
        let e = lab.sub("deleted_tasks_1").await;
        f.want(e["state"] == "running", "deleted_tasks_1", "running", &e);
    }
    f.done()
}

// blueprint-test: P1002-12.halt-survives-a-restart
pub async fn halt_survives(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let s = halted_tasks(lab).await?;
    lab.stop("worker")?;
    let since = now_stamp();
    lab.start("worker").await?;
    tokio::time::sleep(Duration::from_secs(6)).await;
    f.eq("the halt of tasks_1 after a restart", s["halt"].clone(), &lab.sub("tasks_1").await);
    expect(lab, &mut f, &["skip", "tasks_1", "999999"], 1, Some("WRONG_EVENT"))?;
    let event = s["event"].as_str().unwrap_or("").to_string();
    let (code, out, err) = raw_ops(lab, &["skip", "tasks_1", &event])?;
    f.want(code == 0, &format!("`ops skip tasks_1 {event}`"), "exit 0", format!("exit {code}: {out} {err}"));
    let row = lab.row(ROWS, s["planted"].as_str().unwrap_or(""), 60).await;
    f.want(row.as_ref().is_some_and(|r| r["title"] == GOOD), "the next event", "its row within 60 s", json!(row));
    let worker = lab.c("worker")?;
    let told = |log: &str| log.lines().any(|l| l.contains("tasks_1") && l.to_lowercase().contains("skip") && l.contains(&event) && !l.contains("ops skip tasks_1"));
    let log = || plain(&format!("{err}\n{}", logs_since(&worker, &since)));
    f.want(lab.until(60, async || told(&log()).then_some(())).await.is_some(), "the log of the skip", &format!("a line with tasks_1 and {event}"), brief(&log(), 300));
    let after = lab.wait_state("tasks_1", "running", 60).await;
    lab.record("skipped", json!({ "state": after, "row": row }));
    lab.keep();
    f.done()
}

// blueprint-test: P1002-15.undecodable-event-halts-and-skip-passes-it
pub async fn undecodable(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    if lab.recall("skipped").is_none() {
        let s = halted_tasks(lab).await?;
        expect(lab, &mut f, &["skip", "tasks_1", s["event"].as_str().unwrap_or("")], 0, None)?;
        let row = lab.row(ROWS, s["planted"].as_str().unwrap_or(""), 60).await;
        let state = lab.wait_state("tasks_1", "running", 60).await;
        lab.record("skipped", json!({ "state": state, "row": row }));
        lab.keep();
    }
    let (s, after) = (lab.recall("halted tasks").unwrap_or(Value::Null), lab.recall("skipped").unwrap_or(Value::Null));
    f.eq("the row of the task before the skip", Value::Null, &s["row"]);
    f.want(s["halt"]["error"].as_str().is_some_and(|e| e.contains("title")), "the error of the halt", "names the field title", &s["halt"]["error"]);
    f.eq("the row after the skip, made by the good event alone", json!({ "id": s["planted"], "title": GOOD, "completed": false }), &after["row"]);
    f.eq("tasks_1 after the skip", json!("running"), &after["state"]["state"]);
    f.done()
}

// ---------------------------------------------------------------- a row the read store refuses

/// A burst of 40 tasks whose fifth row is refused until the halt; then the cause is fixed and `ops retry` runs.
async fn burst(lab: &Lab<'_>) -> Result<Value> {
    if let Some(v) = lab.recall("burst") {
        return Ok(v);
    }
    lab.shared().await?;
    let t = lab.tag();
    lab.validate("rm_tasks", Some(&format!("{{title: {{$ne: 'Schub {t} 5'}}}}")))?;
    let l = lab.at_once((1..=40).map(|i| ("tasks/add-task".to_string(), json!({ "title": format!("Schub {t} {i}") }))).collect()).await;
    let ids: Vec<String> = l.iter().map(|a| a.id()).collect();
    let halt = lab.wait_state("tasks_1", "halted", 60).await;
    lab.validate("rm_tasks", None)?;
    let o = lab.ops(&["retry", "tasks_1"]);
    let start = Instant::now();
    let ran = lab.until(60, async || Some(lab.sub("tasks_1").await).filter(|e| e["state"] == "running")).await.is_some();
    let handled = lab.row(ROWS, &ids[4], 60).await.is_some();
    let secs = start.elapsed().as_secs_f64();
    lab.until(60, async || (all_rows(&lab.cx, ROWS).await.iter().filter(|r| ids.iter().any(|i| r["id"] == i.as_str())).count() == 40).then_some(())).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let rows: Vec<Value> = all_rows(&lab.cx, ROWS).await.into_iter().filter(|r| r["title"].as_str().is_some_and(|x| x.contains(&t))).collect();
    let want: Vec<Value> = ids.iter().enumerate().map(|(i, id)| json!({ "id": id, "title": format!("Schub {t} {}", i + 1), "completed": false })).collect();
    Ok(lab.record("burst", json!({ "accepted": l.iter().filter(|a| a.ok()).count(), "halt": halt, "retry": { "code": o.code, "text": o.text }, "running": ran, "handled": handled, "secs": secs, "rows": rows, "want": want })))
}

fn sorted(v: &Value) -> Vec<String> {
    let mut l: Vec<String> = v.as_array().into_iter().flatten().map(|r| json!([r["id"], r["title"], r["completed"]]).to_string()).collect();
    l.sort();
    l
}

// blueprint-test: P1002-13.repaired-burst-applies-each-once
pub async fn repaired_burst(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let b = burst(lab).await?;
    f.eq("accepted tasks", json!(40), &b["accepted"]);
    f.eq("tasks_1 after the burst", json!("halted"), &b["halt"]["state"]);
    f.eq("exit code of `ops retry tasks_1`", json!(0), &b["retry"]["code"]);
    f.same("rows of the burst", sorted(&b["want"]), sorted(&b["rows"]));
    f.done()
}

// blueprint-test: P1002-13.repair-resumes-without-a-new-event
pub async fn resumes_quietly(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let b = burst(lab).await?;
    f.eq("tasks_1 before the repair", json!("halted"), &b["halt"]["state"]);
    let secs = b["secs"].as_f64().unwrap_or(99.0);
    f.want(b["running"] == true && b["handled"] == true && secs <= 20.0, "tasks_1 after `ops retry`, without a new event", "running and its event handled within 20 s (the rule is 10 s on a free machine)", format!("running {}, handled {}, {secs:.1} s", b["running"], b["handled"]));
    f.done()
}

// blueprint-test: P1002-12.count-survives-a-restart
pub async fn count_survives(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    for attempt in 1..=3 {
        lab.shared().await?;
        let title = format!("Gift {}", lab.tag());
        lab.validate("rm_tasks", Some(&format!("{{title: {{$ne: '{title}'}}}}")))?;
        f.setup("add-task", &lab.post("tasks/add-task", json!({ "title": title })).await);
        let worker = lab.c("worker")?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) && lab.sub("tasks_1").await["attempts"] != 2 {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        docker(&["kill", &worker])?;
        let before = lab.refused("rm_tasks", &title)?;
        let stored = lab.sub("tasks_1").await;
        lab.spoiled();
        if before != 2 || stored["attempts"] != 2 {
            f.note(format!("try {attempt}: the kill came after {before} runs with {} stored, not between the second and the third", stored["attempts"]));
            if attempt == 3 {
                f.want(false, "setup: the worker killed after two failures", "2 runs and attempts 2 in /health/subscriptions", &stored);
            }
            continue;
        }
        lab.start("worker").await?;
        let h = lab.wait_state("tasks_1", "halted", 60).await;
        f.want(h["state"] == "halted" && h["attempts"] == 3, "tasks_1 after the worker started", "halted with attempts 3", &h);
        tokio::time::sleep(Duration::from_secs(3)).await;
        f.same("runs of the event after the start", 1, lab.refused("rm_tasks", &title)? - before);
        break;
    }
    lab.validate("rm_tasks", None)?;
    f.done()
}

// ---------------------------------------------------------------- ops

// blueprint-test: P1002-13.ops-prints-json-and-exit-codes
pub async fn json_and_exit_codes(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let j = expect(lab, &mut f, &["status"], 0, None)?;
    f.want(j.is_object(), "stdout of `ops status`", "one JSON document", &j);
    for (args, code, error) in [
        (vec!["retry", "titles_1"], 1, "NOT_HALTED"),
        (vec!["retry", "nope_1"], 2, "UNKNOWN_SUBSCRIPTION"),
        (vec!["retry-instance", "nope", "l1"], 2, "UNKNOWN_PROCESS"),
        (vec!["retry-instance", "pm_loan_watch_1", "nope"], 2, "UNKNOWN_INSTANCE"),
    ] {
        expect(lab, &mut f, &args, code, Some(error))?;
    }
    for args in [vec![], vec!["fly"]] {
        let (code, out, err) = raw_ops(lab, &args)?;
        f.want(code == 64 && out.is_empty() && !err.is_empty(), &format!("`ops {}`", args.join(" ")), "exit 64, nothing on stdout, the usage on stderr", format!("exit {code}, stdout {out:?}, stderr {err:?}"));
    }
    f.done()
}

// blueprint-test: P1002-13.ops-without-a-store-exits-3
pub async fn without_a_store(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let rs = lab.read_store()?;
    let worker = lab.role("worker")?;
    let wrong = lab.wrong_env(&worker, &super::lab::Wrong::ReadStoreLogin)?;
    let c = lab.c("worker")?;
    let mut args: Vec<String> = vec!["exec".into()];
    for (k, v) in &wrong {
        args.extend(["-e".to_string(), format!("{k}={}", v.as_str().unwrap_or(""))]);
    }
    args.extend([c, "ops".into(), "status".into()]);
    let out = Command::new("docker").args(&args).output()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let error = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null)["error"].clone();
    f.want(out.status.code() == Some(3) && error == "MISCONFIGURED", "`ops status` with a wrong read store password", "exit 3 and MISCONFIGURED", format!("exit {:?}: {text} {}", out.status.code(), brief(&String::from_utf8_lossy(&out.stderr), 200)));
    let deny = lab.refuse_as(&rs.name);
    lab.stop(&rs.name)?;
    expect(lab, &mut f, &["status"], 3, Some("STORE_UNAVAILABLE"))?;
    lab.accept_again(&rs.name, &deny?).await?;
    lab.all_running(60).await;
    f.done()
}

fn halt_on(command: &Value) -> Value {
    json!({ "error": "x", "command": { "id": command["id"], "type": command["command"] }, "event": null, "attempts": 3, "since": "2026-01-01T00:00:00.000Z" })
}

// blueprint-test: P1002-13.skip-instance-drops-only-the-named-one
pub async fn skip_instance(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(d) = process::watched_loan(lab, &mut f).await else { return f.done() };
    let id = id_of(&d);
    let (first, second) = (owed_fine(&d, 1, 111), owed_fine(&d, 2, 222));
    let planted = with(&d, json!({ "outbox": [first, second], "halted": halt_on(&first) }));
    lab.put(PM, std::slice::from_ref(&planted))?;
    expect(lab, &mut f, &["skip-instance", "pm_loan_watch_1", &id, "wrong"], 1, Some("WRONG_EVENT"))?;
    f.eq("the instance after a skip with the wrong id", planted, &lab.doc(PM, &id)?);
    expect(lab, &mut f, &["skip-instance", "pm_loan_watch_1", &id, first["id"].as_str().unwrap_or("")], 0, None)?;
    lab.until(60, async || process::fines(lab, &id).await.ok().filter(|l| !l.is_empty())).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    f.same("amounts of the fines charged after the skip", vec![222], process::fines(lab, &id).await?);
    f.eq("the outbox afterwards", json!([]), &lab.wait_doc(PM, &id, 60, |d| d["outbox"] == json!([])).await["outbox"]);
    expect(lab, &mut f, &["skip-instance", "pm_loan_watch_1", &id, first["id"].as_str().unwrap_or("")], 1, Some("NOT_HALTED"))?;
    f.done()
}

fn inbox(lab: &Lab<'_>, id: &str) -> Result<Vec<Value>> {
    let mut l = lab.docs("pm_loan_watch_inbox", json!({ "instance": id }))?;
    l.sort_by_key(|d| d["position"].as_i64());
    Ok(l)
}

async fn wait_inbox(lab: &Lab<'_>, id: &str, n: usize) -> Result<Vec<Value>> {
    lab.until(60, async || inbox(lab, id).ok().filter(|l| l.len() == n)).await;
    inbox(lab, id)
}

async fn positions(lab: &Lab<'_>, loan: &str, n: usize) -> Result<Vec<i64>> {
    Ok(lab.wait_events("loan-renewed", loan, n, 60).await?.iter().map(StoredEvent::position).collect())
}

// blueprint-test: P1002-13.retry-instance-applies-its-inbox
pub async fn retry_instance(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(d) = process::watched_loan(lab, &mut f).await else { return f.done() };
    let id = id_of(&d);
    let owed = owed_fine(&d, 1, 200);
    lab.put(PM, &[with(&d, json!({ "outbox": [owed], "halted": halt_on(&owed) }))])?;
    if !process::renew(lab, &mut f, &id, 3).await {
        return f.done();
    }
    let at = positions(lab, &id, 1).await?;
    f.same("parked events before the repair", 1, wait_inbox(lab, &id, 1).await?.len());
    expect(lab, &mut f, &["retry-instance", "pm_loan_watch_1", &id], 0, None)?;
    expect(lab, &mut f, &["retry-instance", "pm_loan_watch_1", &id], 1, Some("NOT_HALTED"))?;
    let d = lab.wait_doc(PM, &id, 60, |d| d["position"].as_i64() == at.first().copied() && d["outbox"] == json!([])).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    f.same("amounts of the fines charged", vec![200], process::fines(lab, &id).await?);
    f.want(d["position"].as_i64() == at.first().copied() && d["timers"]["remind"]["due"].as_str().is_some_and(|t| t.starts_with("2099-03-01")), "the instance after the repair", &format!("position {at:?} and `remind` of the renewal"), &d);
    lab.until(60, async || inbox(lab, &id).ok().filter(Vec::is_empty)).await;
    f.same("parked events afterwards", 0, inbox(lab, &id)?.len());
    f.done()
}

// blueprint-test: P1002-12.halted-instance-parks-in-order
pub async fn parks_in_order(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let Some(d) = process::watched_loan(lab, &mut f).await else { return f.done() };
    let Some(other) = process::watched_loan(lab, &mut f).await else { return f.done() };
    let (id, oid) = (id_of(&d), id_of(&other));
    let halt = json!({ "error": "x", "command": null, "event": { "id": "1", "type": "library.loan.loan-renewed" }, "attempts": 3, "since": "2026-01-01T00:00:00.000Z" });
    lab.put(PM, &[with(&d, json!({ "halted": halt }))])?;
    if !(process::renew(lab, &mut f, &id, 3).await && process::renew(lab, &mut f, &id, 4).await && process::renew(lab, &mut f, &oid, 5).await) {
        return f.done();
    }
    let at = positions(lab, &id, 2).await?;
    let parked: Vec<i64> = wait_inbox(lab, &id, 2).await?.iter().filter_map(|x| x["position"].as_i64()).collect();
    f.same("positions in app.pm_loan_watch_inbox", at.clone(), parked);
    f.eq("position of the halted instance", d["position"].clone(), &lab.doc(PM, &id)?["position"]);
    let far = positions(lab, &oid, 1).await?;
    let o = lab.wait_doc(PM, &oid, 60, |d| d["position"].as_i64() == far.first().copied()).await;
    f.want(o["position"].as_i64() == far.first().copied(), "position of the other instance", &format!("{far:?}"), &o["position"]);
    expect(lab, &mut f, &["retry-instance", "pm_loan_watch_1", &id], 0, None)?;
    let d = lab.wait_doc(PM, &id, 60, |d| d["position"].as_i64() == at.last().copied() && d["parked"] != true).await;
    f.want(d["position"].as_i64() == at.last().copied() && d["timers"]["remind"]["due"].as_str().is_some_and(|t| t.starts_with("2099-04-01")), "the instance after the repair", &format!("position {:?} and `remind` of the second renewal", at.last()), &d);
    f.want(d.get("parked").is_none_or(|p| p == false), "its field parked", "absent or false", &d["parked"]);
    f.same("parked events afterwards", 0, inbox(lab, &id)?.len());
    f.done()
}

// blueprint-test: R7-14.changed-event-is-found-on-a-running-stack
pub async fn changed_event(lab: &Lab<'_>) -> Result<Outcome> {
    lab.fresh().await?;
    let mut f = Found::default();
    for i in 0..20 {
        f.setup("register-reader", &lab.post("members/register-reader", json!({ "name": format!("Leser {i}"), "email": format!("v{i}.{}@example.org", lab.tag()) })).await);
    }
    let all = lab.events().await?;
    let j = expect(lab, &mut f, &["verify"], 0, None)?;
    f.want(j["intact"] == true && j["checked"] == all.len(), "`ops verify` on untouched events", &format!("intact true, checked {}", all.len()), &j);
    let middle = &all[all.len() / 2];
    let column = if middle.raw.get("payload").is_some() { "payload" } else { "data" };
    let changed = middle.raw[column].to_string().replace("Leser ", "Falscher ");
    let ty = lab.sql(&format!("SELECT data_type FROM information_schema.columns WHERE table_name = 'eventstore' AND column_name = '{column}'"))?;
    lab.sql(&format!("UPDATE eventstore SET {column} = $ct${changed}$ct$::{} WHERE id = {}", ty.trim(), middle.id))?;
    let j = expect(lab, &mut f, &["verify"], 1, None)?;
    f.eq("brokenAt after one event was changed", json!(middle.id), &j["brokenAt"]);
    f.done()
}
