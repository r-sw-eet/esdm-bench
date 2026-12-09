//! The domain console contract (1003) and what a state machine refuses (0001).

use super::super::*;
use super::lab::{Ans, Found, Lab};

/// One task, added and renamed on empty stores: `{id, events}` as `/_dev/events` answered.
async fn one_task(lab: &Lab<'_>) -> Result<Value> {
    if let Some(v) = lab.recall("one task") {
        return Ok(v);
    }
    lab.fresh().await?;
    let a = lab.post("tasks/add-task", json!({ "title": "alt" })).await;
    let b = lab.post("tasks/rename-task", json!({ "id": a.id(), "title": "neu" })).await;
    if !a.ok() || !b.ok() {
        bail!("add-task answered {}, rename-task {}", a.show(), b.show());
    }
    let events = lab.until(60, async || Some(lab.get("_dev/events").await).filter(|e| e.body.as_array().is_some_and(|l| l.len() >= 2))).await;
    let events = events.map(|e| e.body).unwrap_or(Value::Null);
    let gone = lab.post("tasks/delete-task", json!({ "id": a.id() })).await;
    let empty = wait_total(&lab.cx, "tasks/list-tasks", |n| n == 0, Duration::from_secs(60)).await;
    if gone.ok() && empty == Some(0) {
        lab.keep();
    }
    Ok(lab.record("one task", json!({ "id": a.id(), "events": events })))
}

// blueprint-test: P1003-4.event-rows-have-the-stated-fields
pub async fn event_rows(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let t = one_task(lab).await?;
    let rows = t["events"].as_array().cloned().unwrap_or_default();
    f.same("rows of /_dev/events", 2, rows.len());
    for (row, (title, event)) in rows.iter().zip([("neu", "renamed"), ("alt", "added")]) {
        let good = !row["id"].is_null()
            && row["aggregate"] == "task"
            && row["aggregate_id"] == t["id"]
            && row.get("playhead").is_some()
            && row["event"].as_str().is_some_and(|e| e.ends_with(event))
            && row["payload"].is_object()
            && row["payload"]["title"] == title
            && row["recorded_on"].is_string();
        f.want(good, &format!("the row of the task-{event} event"), &format!("id, aggregate task, aggregate_id {}, playhead, event, payload with the title {title}, recorded_on", t["id"]), row);
    }
    f.done()
}

// blueprint-test: P1003.dev-events-carry-a-playhead-or-null
pub async fn playhead(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let t = one_task(lab).await?;
    let rows = t["events"].as_array().cloned().unwrap_or_default();
    let titles: Vec<&Value> = rows.iter().map(|r| &r["payload"]["title"]).collect();
    f.want(titles == [&json!("neu"), &json!("alt")], "order of /_dev/events", "newest first", format!("{titles:?}"));
    let want = if lab.is_pg() { json!([2, 1]) } else { json!([null, null]) };
    f.want(rows.iter().all(|r| r.get("playhead").is_some()), "playhead", "in every row", &t["events"]);
    f.eq("playhead", want, &json!(rows.iter().map(|r| r["playhead"].clone()).collect::<Vec<_>>()));
    f.done()
}

// blueprint-test: R7-18.dev-events-answers-the-newest-fifty
pub async fn newest_fifty(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    super::query::sixty_tasks(lab).await?;
    let a = lab.get("_dev/events").await;
    let titles: Vec<String> = a.body.as_array().into_iter().flatten().filter_map(|r| r["payload"]["title"].as_str().map(String::from)).collect();
    f.same("titles in /_dev/events", (11..=60).rev().map(|i| format!("Aufgabe {i}")).collect::<Vec<_>>(), titles);
    f.done()
}

// blueprint-test: P0001.command-outside-its-states-is-refused
pub async fn outside_its_states(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let o = lab.post("orders/place-order", json!({ "customerName": "Muster", "total": 20 })).await;
    if f.setup("place-order", &o) {
        let a = lab.post("orders/ship-order", json!({ "id": o.id() })).await;
        let good = a.status == 409 && a.message() == "ship-order is not allowed while \"placed\"" && a.body["details"] == json!({ "errorCode": "ILLEGAL_TRANSITION", "command": "ship-order" });
        f.want(good, "ship-order of a placed order", "409 `ship-order is not allowed while \"placed\"` with details {errorCode: ILLEGAL_TRANSITION, command: ship-order}", a.show());
        let stored: Vec<String> = lab.events().await?.iter().filter(|e| e.of(&o.id())).map(|e| e.ty.clone()).collect();
        f.want(stored.len() == 1, "events of the order", "only order-placed", format!("{stored:?}"));
    }
    f.done()
}

fn in_contexts<'v>(cat: &'v Value, list: &'v str) -> impl Iterator<Item = &'v Value> {
    cat["contexts"].as_array().into_iter().flatten().flat_map(move |c| c[list].as_array().into_iter().flatten())
}

fn names(l: &Value) -> Vec<String> {
    l.as_array().into_iter().flatten().filter_map(|c| c["name"].as_str().map(String::from)).collect()
}

// blueprint-test: P1003.catalog-describes-the-app
pub async fn catalog(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let cat = lab.get("_dev/catalog").await;
    f.same("status of /_dev/catalog", 200, cat.status);
    let open = json!({ "from": ["open"], "when": null });
    let todo = lab.cx.app == "todo";
    let commands = if todo {
        vec![("add-task", "/tasks/add-task", "create", Value::Null), ("rename-task", "/tasks/rename-task", "mutate", open.clone()), ("set-completion", "/tasks/set-completion", "mutate", open.clone()), ("delete-task", "/tasks/delete-task", "delete", open)]
    } else {
        vec![("settle-payment", "/billing/settle-payment", "create", Value::Null), ("list-company", "/listing/list-company", "create", Value::Null)]
    };
    f.eq("domain", json!(if todo { "todo" } else { "storefront" }), &cat.body["domain"]);
    f.same("commands", commands.iter().map(|c| c.0.to_string()).collect::<BTreeSet<_>>(), in_contexts(&cat.body, "commands").filter_map(|c| c["name"].as_str().map(String::from)).collect());
    for (name, path, lifecycle, guard) in commands {
        let c = in_contexts(&cat.body, "commands").find(|c| c["name"] == name).cloned().unwrap_or(Value::Null);
        f.want(c["path"] == path && c["lifecycle"] == lifecycle && c["guard"] == guard, &format!("command {name}"), &format!("path {path}, lifecycle {lifecycle}, guard {guard}"), &c);
    }
    if !todo {
        let hook = "/hooks/psp/payment-settled";
        let want = json!([
            { "name": "psp", "direction": "bidirectional", "category": "payment",
              "capabilities": [{ "name": "create-charge", "wired": "call", "method": "POST", "path": "/charges" }, { "name": "receive-payment-settled", "wired": "route", "method": "POST", "path": hook }],
              "routes": [{ "capability": "receive-payment-settled", "path": hook, "command": "settle-payment" }] },
            { "name": "postbox", "direction": "outbound", "category": "mail",
              "capabilities": [{ "name": "send-transactional-template", "wired": "call", "method": "POST", "path": "/smtp/email" }], "routes": [] },
        ]);
        let systems = cat.body["externalSystems"].as_array().cloned().unwrap_or_default();
        f.same("external systems", 2, systems.len());
        for w in want.as_array().into_iter().flatten() {
            let s = systems.iter().find(|s| s["name"] == w["name"]).cloned().unwrap_or(Value::Null);
            f.eq(&format!("external system {}", w["name"]), w.clone(), &s);
        }
        return f.done();
    }
    let t = lab.post("tasks/add-task", json!({ "title": "Spalten" })).await;
    let d = lab.post("tasks/add-task", json!({ "title": "weg" })).await;
    f.setup("delete-task", &lab.post("tasks/delete-task", json!({ "id": d.id() })).await);
    for (name, list, columns, id) in [("tasks", "/tasks/list-tasks", vec!["id", "title", "completed"], t.id()), ("deleted-tasks", "/tasks/list-deleted-tasks", vec!["id", "title"], d.id())] {
        let m = in_contexts(&cat.body, "readModels").find(|m| m["name"] == name).cloned().unwrap_or(Value::Null);
        f.eq(&format!("listPath of {name}"), json!(list), &m["listPath"]);
        f.same(&format!("columns of {name}"), columns.iter().map(|c| c.to_string()).collect(), names(&m["columns"]));
        let row = lab.row(&list[1..], &id, 60).await.unwrap_or(Value::Null);
        let keys: BTreeSet<String> = row.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        f.same(&format!("columns of a row of {list}"), names(&m["columns"]).into_iter().collect::<BTreeSet<_>>(), keys);
    }
    f.done()
}

// blueprint-test: P1003.guard-hints-are-in-the-catalog
pub async fn guard_hints(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let cat = lab.get("_dev/catalog").await;
    let command = |n: &str| in_contexts(&cat.body, "commands").find(|c| c["name"] == n).cloned().unwrap_or(Value::Null);
    let renew = command("renew-loan");
    f.eq("guard of renew-loan", json!({ "from": ["on-loan", "reminded"], "when": "heldFor = \"\"" }), &renew["guard"]);
    // `renew-loan` takes no heldFor; the command with the same guard that does is `place-hold`.
    let hold = command("place-hold");
    let hint = hold["fields"].as_array().into_iter().flatten().find(|x| x["name"] == "heldFor").map(|x| x["feel"].clone()).unwrap_or(Value::Null);
    f.eq("hint for the field heldFor", json!({ "temporal": null, "values": [""], "rules": ["heldFor = \"\""] }), &hint);
    f.done()
}

// blueprint-test: P1003-2.catalog-has-the-state-machine
pub async fn state_machine(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let cat = lab.get("_dev/catalog").await;
    let m = in_contexts(&cat.body, "readModels").find(|m| m["name"] == "fines").cloned().unwrap_or(Value::Null);
    let want = json!({
        "statusColumn": "status", "initial": "outstanding",
        "states": [{ "name": "outstanding", "final": false }, { "name": "paid", "final": true }, { "name": "waived", "final": true }],
        "admits": [{ "command": "pay-fine", "from": ["outstanding"], "when": "amount > 0", "to": "paid" }, { "command": "waive-fine", "from": ["outstanding"], "when": null, "to": "waived" }],
    });
    f.eq("stateMachine of the read model fines", want, &m["stateMachine"]);
    f.done()
}

// blueprint-test: P1003-3.app-without-a-diagram-answers-empty
pub async fn no_diagram(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let a = lab.get("_dev/bpmn").await;
    f.want(a.status == 200 && a.raw.is_empty(), "GET /_dev/bpmn", "200 and an empty body", format!("{} and {} bytes: {}", a.status, a.raw.len(), a.show()));
    f.done()
}

// blueprint-test: P1003-3.app-serves-its-diagram
pub async fn diagram(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let file = std::fs::read_to_string(lab.cx.st.dir.join("authoring/order.bpmn"))?;
    let a = lab.get("_dev/bpmn").await;
    let kind = a.headers.get("content-type").cloned().unwrap_or_default();
    f.same("status of /_dev/bpmn", 200, a.status);
    f.want(kind.split(';').next() == Some("application/xml"), "its Content-Type", "application/xml", kind);
    f.want(a.raw == file, "its body", &format!("the {} bytes of order.bpmn", file.len()), format!("{} bytes", a.raw.len()));
    f.done()
}

// blueprint-test: P1003-5.every-route-answers-another-origin
pub async fn other_origin(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let origin = ("origin", "http://console.example");
    let lists = |a: &Ans, h: &str, want: &[&str]| {
        let v = a.headers.get(h).cloned().unwrap_or_default().to_lowercase();
        let have: Vec<&str> = v.split(',').map(str::trim).collect();
        have.contains(&"*") || want.iter().all(|w| have.contains(w))
    };
    for path in ["tasks/add-task", "tasks/list-tasks", "_dev/catalog"] {
        let a = lab.request("OPTIONS", path, &[origin, ("access-control-request-method", "POST"), ("access-control-request-headers", "content-type")], None, Duration::from_secs(10)).await;
        let good = a.ok() && a.headers.get("access-control-allow-origin").is_some_and(|o| o == "*") && lists(&a, "access-control-allow-methods", &["get", "post", "options"]) && lists(&a, "access-control-allow-headers", &["content-type"]);
        f.want(good, &format!("OPTIONS /{path}"), "2xx, any origin, the methods GET, POST and OPTIONS, the header Content-Type", format!("{} {:?}", a.status, a.headers));
    }
    for path in ["tasks/list-tasks", "_dev/catalog"] {
        let a = lab.request("GET", path, &[origin], None, Duration::from_secs(10)).await;
        f.same(&format!("Access-Control-Allow-Origin of GET /{path}"), Some("*".to_string()), a.headers.get("access-control-allow-origin").cloned());
    }
    f.done()
}

// blueprint-test: R10-16.unknown-path-has-the-envelope
pub async fn unknown_path(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let o = lab.one_off("api", "without DEV_CONSOLE", &BTreeMap::from([("DEV_CONSOLE".to_string(), Value::Null)]), &[])?;
    let seen = deployed(lab, &o.id, &mut f).await;
    let _ = docker(&["rm", "-f", "-v", &o.id]);
    seen?;
    f.done()
}

/// Asks an api that runs as it is deployed: its own container, reached by its address.
async fn deployed(lab: &Lab<'_>, container: &str, f: &mut Found) -> Result<()> {
    let env = inspect(container, "{{range .Config.Env}}{{println .}}{{end}}");
    f.want(!env.lines().any(|l| l.starts_with("DEV_CONSOLE=")), "setup: the environment of the second api", "no DEV_CONSOLE", "it is set");
    let base = lab.base_of(container)?;
    let client = &lab.cx.api.client;
    stack::wait_ready(client, &base, Duration::from_secs(180)).await?;
    let want = json!({ "error": "NOT_FOUND", "message": "There is nothing at this path", "details": { "errorCode": "NOT_FOUND" } });
    for (method, path) in [("GET", "/"), ("GET", "/no/such/path"), ("GET", "/_dev/catalog"), ("GET", "/_dev/events"), ("GET", "/enrolment/open-course"), ("POST", "/enrolment/cancel-course")] {
        let r = if method == "GET" { client.get(format!("{base}{path}")) } else { client.post(format!("{base}{path}")).header("content-type", "application/json").body("{\"id\":\"c1\"}") };
        let a = Ans::of(r.timeout(Duration::from_secs(10))).await;
        let kind = a.headers.get("content-type").cloned().unwrap_or_default();
        f.want(a.status == 404 && a.body == want && kind.starts_with("application/json"), &format!("{method} {path}"), &format!("404 application/json {want}"), format!("{} {kind} {}", a.status, brief(&a.raw, 200)));
    }
    Ok(())
}
