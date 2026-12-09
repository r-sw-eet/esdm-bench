//! What a generated app looks like from outside: its compose file, names and formats (1001 sections 2 and 4).

use super::super::*;
use super::lab::{Found, Lab};

/// The app's own compose file as compose reads it; `raw` keeps the references to the environment.
pub(super) fn compose_file(lab: &Lab<'_>, raw: bool) -> Result<Value> {
    let mut args = vec!["compose", "-f", "compose.yaml", "config", "--format", "json"];
    if raw {
        args.push("--no-interpolate");
    }
    let out = Command::new("docker").args(&args).current_dir(&lab.cx.st.compose_dir).output()?;
    if !out.status.success() {
        bail!("docker compose config: {}", brief(&String::from_utf8_lossy(&out.stderr), 300));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn env_of(svc: &Value) -> BTreeMap<String, String> {
    let text = |v: &Value| v.as_str().map(String::from).unwrap_or_else(|| if v.is_null() { String::new() } else { v.to_string() });
    match &svc["environment"] {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
        Value::Array(l) => l.iter().filter_map(Value::as_str).map(|s| s.split_once('=').unwrap_or((s, ""))).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        _ => BTreeMap::new(),
    }
}

/// Seconds of a duration as compose prints it (`30s`, `2m0s`, `1m30s`).
fn seconds(v: &Value) -> Option<f64> {
    let (mut total, mut num) = (0.0, String::new());
    let text = v.as_str()?.replace("ms", "u");
    for c in text.chars() {
        let unit = match c {
            'h' => 3600.0,
            'm' => 60.0,
            's' => 1.0,
            'u' => 0.001,
            c => {
                num.push(c);
                continue;
            }
        };
        total += num.parse::<f64>().ok()? * unit;
        num.clear();
    }
    Some(total)
}

fn test_line(svc: &Value) -> String {
    match &svc["healthcheck"]["test"] {
        Value::Array(l) => l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
        v => v.as_str().unwrap_or("").to_string(),
    }
}

// blueprint-test: P1001-2.store-image-is-pinned
pub async fn store_image_is_pinned(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let c = compose_file(lab, false)?;
    let images: Vec<String> = c["services"].as_object().into_iter().flatten().filter_map(|(_, s)| s["image"].as_str()).filter(|i| i.contains("eventsourcingdb")).map(String::from).collect();
    let version = |i: &str| -> Option<Vec<u64>> { i.rsplit_once(':')?.1.split('.').map(|p| p.parse().ok()).collect::<Option<Vec<u64>>>().filter(|v| v.len() == 3) };
    f.want(images.len() == 1 && images.first().and_then(|i| version(i)).is_some_and(|v| v >= vec![1, 3, 0]), "EventSourcingDB images", "one, with a version x.y.z of at least 1.3.0", format!("{images:?}"));
    f.done()
}

// blueprint-test: P1001-2.compose-runs-two-roles-of-one-image
pub async fn two_roles_of_one_image(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let c = compose_file(lab, true)?;
    let image = |s: &str| lab.c(s).map(|c| inspect(&c, "{{.Image}}")).unwrap_or_else(|e| format!("{e:#}"));
    f.want(image("api") == image("worker"), "the image of api and worker", "the same", format!("{} and {}", image("api"), image("worker")));
    for role in ROLES {
        let s = &c["services"][role];
        f.same(&format!("APP_ROLE of {role}"), role.to_string(), env_of(s).get("APP_ROLE").cloned().unwrap_or_default());
        f.eq(&format!("restart of {role}"), json!("unless-stopped"), &s["restart"]);
    }
    let w = &c["services"]["worker"];
    f.want(w["ports"].as_array().is_none_or(|p| p.is_empty()), "ports of the worker", "none", &w["ports"]);
    f.want(test_line(w).contains("ops status --alive"), "healthcheck of the worker", "`ops status --alive`", test_line(w));
    let env = env_of(w);
    for k in ["POSTBOX_BASE_URL", "POSTBOX_API_KEY", "PSP_BASE_URL", "PSP_API_KEY"] {
        f.want(env.contains_key(k), "outbound settings of the worker", k, format!("{:?}", env.keys().collect::<Vec<_>>()));
    }
    f.done()
}

// blueprint-test: P1001-2.postgres-stack-has-no-other-store
pub async fn no_other_store(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let c = compose_file(lab, true)?;
    let foreign = |s: &str| ["esdb", "eventsourcingdb"].iter().any(|w| s.to_lowercase().contains(w));
    for (name, s) in c["services"].as_object().into_iter().flatten() {
        let image = s["image"].as_str().unwrap_or("");
        f.want(!foreign(name) && !foreign(image), "services", "no EventSourcingDB", format!("{name} {image}"));
        for (k, v) in env_of(s) {
            f.want(!foreign(&k) && !foreign(&v), &format!("variables of {name}"), "none for EventSourcingDB", format!("{k}={v}"));
        }
    }
    f.done()
}

// blueprint-test: S4.containers-have-the-family-limits-and-healthchecks
pub async fn limits_and_healthchecks(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let c = compose_file(lab, false)?;
    for (name, s) in c["services"].as_object().into_iter().flatten() {
        f.eq(&format!("restart of {name}"), json!("unless-stopped"), &s["restart"]);
        if ROLES.contains(&name.as_str()) {
            let number = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|x| x.parse().ok()));
            let limit = &s["deploy"]["resources"]["limits"];
            let cpus = number(&limit["cpus"]).or_else(|| number(&s["cpus"]));
            let memory = number(&limit["memory"]).or_else(|| number(&s["mem_limit"]));
            f.same(&format!("cpus of {name}"), Some(2.0), cpus);
            f.same(&format!("memory of {name} in bytes"), Some(1_073_741_824.0), memory);
        }
        let h = &s["healthcheck"];
        if !h.is_object() && !ROLES.contains(&name.as_str()) {
            continue;
        }
        for (key, want) in [("interval", 30.0), ("timeout", 5.0), ("start_period", 120.0), ("start_interval", 1.0)] {
            f.same(&format!("healthcheck {key} of {name} in seconds"), Some(want), seconds(&h[key]));
        }
        f.eq(&format!("healthcheck retries of {name}"), json!(3), &h["retries"]);
    }
    let api = test_line(&c["services"]["api"]);
    if !api.contains("/health") {
        // A helper inside the image hides its request, so it must tell a served /health from none.
        let args: Vec<&str> = api.trim_start_matches("CMD-SHELL ").trim_start_matches("CMD ").split(' ').collect();
        let run = |role: &str| -> Result<bool> { Ok(docker(&[&["exec", lab.c(role)?.as_str()], args.as_slice()].concat()).is_ok()) };
        f.same(&format!("`{api}` beside a served /health and beside none"), (true, false), (run("api")?, run("worker")?));
    }
    f.done()
}

/// `NAME = value` or `NAME: value` in a settings file, where the value is neither empty nor a reference.
fn literal<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = &line[line.find(name)? + name.len()..];
    let rest = rest.trim_start_matches(['"', '\'', ' ']);
    let value = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':'))?.trim().trim_matches(['"', '\'', ',']);
    (!value.is_empty() && !value.starts_with('$') && !value.starts_with("%env") && !value.starts_with('#')).then_some(value)
}

// blueprint-test: P0010.secrets-are-environment-references
pub async fn secrets_are_references(lab: &Lab<'_>) -> Result<Outcome> {
    let mut f = Found::default();
    let c = compose_file(lab, true)?;
    let names = ["PSP_API_KEY", "PSP_WEBHOOK_SECRET", "POSTBOX_API_KEY", "PSP_BASE_URL", "POSTBOX_BASE_URL"];
    for n in names {
        let found: Vec<String> = ROLES.iter().filter_map(|r| env_of(&c["services"][*r]).get(n).cloned()).collect();
        let good = !found.is_empty() && found.iter().all(|v| *v == format!("${{{n}:-}}") || *v == format!("${{{n}-}}"));
        f.want(good, n, &format!("${{{n}:-}}"), format!("{found:?}"));
    }
    let mut dirs = vec![lab.cx.st.compose_dir.clone()];
    let settings = ["yaml", "yml", "json", "toml", "properties", "ini", "conf", "sh", "env", "dist"];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d)? {
            let p = e?.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            if p.is_dir() {
                if !["node_modules", "vendor", "target", ".git"].contains(&name.as_str()) {
                    dirs.push(p);
                }
                continue;
            }
            let own = name == "compose.bench.yaml" || name.starts_with("compose.one");
            let is_settings = name.starts_with(".env") || name.starts_with("Dockerfile") || p.extension().and_then(|x| x.to_str()).is_some_and(|x| settings.contains(&x));
            if own || !is_settings {
                continue;
            }
            for line in std::fs::read_to_string(&p).unwrap_or_default().lines() {
                for n in &names[..3] {
                    f.want(literal(line, n).is_none(), &format!("{}: {n}", p.strip_prefix(&lab.cx.st.compose_dir).unwrap_or(&p).display()), "no value", "a value");
                }
            }
        }
    }
    f.done()
}

// blueprint-test: P1001-4.subscriptions-have-the-family-ids
pub async fn subscription_ids(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let want: BTreeSet<String> = [
        "titles_1", "catalog_1", "loans_1", "fines_1", "readers_1", "policy_stock_first_copy_1", "policy_open_loan_on_check_out_1", "policy_block_on_fee_1", "policy_unblock_on_payment_1",
        "pm_loan_watch_1", "handler_send_loan_reminder_1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let list = lab.subs().await;
    f.same("number of entries", want.len(), list.len());
    f.same("ids in /health/subscriptions", want, list.iter().map(sid).collect());
    f.done()
}

// blueprint-test: S4.read-store-database-is-app
pub async fn database_is_app(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let c = compose_file(lab, false)?;
    for role in ROLES {
        f.same(&format!("MONGO_DB of {role}"), Some("app".to_string()), env_of(&c["services"][role]).get("MONGO_DB").cloned());
    }
    let t = lab.post("tasks/add-task", json!({ "title": "database" })).await;
    if f.setup("add-task", &t) {
        lab.row("tasks/list-tasks", &t.id(), 60).await;
    }
    let v = lab.js("print(JSON.stringify(db.adminCommand({listDatabases: 1, nameOnly: true}).databases.map(x => x.name).filter(n => !['admin', 'config', 'local'].includes(n))))")?;
    f.eq("databases in the read store", json!(["app"]), &v);
    f.done()
}

// blueprint-test: P1001-2.wrong-role-exits-64
pub async fn wrong_role(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let mut started = Vec::new();
    for (case, v) in [("unset", Value::Null), ("empty", json!("")), ("both", json!("both"))] {
        started.push(lab.one_off("api", case, &BTreeMap::from([("APP_ROLE".to_string(), v)]), &[])?);
    }
    for (o, e) in lab.ended(started, 60).await {
        f.same(&format!("exit code with APP_ROLE {}", o.case), Some(64), e.code);
        f.want(["api", "worker", "all"].iter().all(|r| e.log.contains(r)), &format!("log with APP_ROLE {}", o.case), "the allowed roles api, worker, all", &e.log);
    }
    f.done()
}

// blueprint-test: P1001-4.events-have-the-family-wire-format
pub async fn wire_format(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let a = lab.request("POST", "tasks/add-task", &[("x-correlation-id", "c1")], Some("{\"title\":\"wire\"}"), Duration::from_secs(20)).await;
    if !f.setup("add-task", &a) {
        return f.done();
    }
    let id = a.id();
    let Some(e) = lab.events_of("task-added", &id).await?.into_iter().next() else {
        f.want(false, "the event store", &format!("a task-added event whose subject ends in {id}"), "none");
        return f.done();
    };
    f.same("subject", format!("/task/{id}"), e.subject.clone());
    f.same("source", "https://esdm-extensions.io/todo".to_string(), e.source.clone());
    f.same("type", "todo.task.task-added".to_string(), e.ty.clone());
    f.eq("payload", json!({ "id": id, "title": "wire" }), &e.payload);
    f.same("correlation id", Some("c1".to_string()), e.correlation.clone());
    if !lab.is_pg() {
        let keys: BTreeSet<&String> = e.raw["data"].as_object().map(|o| o.keys().collect()).unwrap_or_default();
        f.same("keys of data", "{\"nimbusMeta\", \"payload\"}".to_string(), format!("{keys:?}"));
    }
    f.done()
}

/// Waits until a session waits for the advisory lock `key`.
async fn waits_for(lab: &Lab<'_>, key: u32, secs: u64) -> bool {
    lab.until(secs, async || {
        let n = lab.sql(&format!("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND classid = 0 AND objid = {key}")).unwrap_or_default();
        (n.trim() != "0" && !n.trim().is_empty()).then_some(())
    })
    .await
    .is_some()
}

// blueprint-test: P1001-4.postgres-names-are-the-family-names
pub async fn postgres_names(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let table = lab.sql("SELECT count(*) FROM information_schema.tables WHERE table_name = 'eventstore'")?;
    f.same("tables named eventstore", "1".to_string(), table.trim().to_string());
    let pg = pg_of(lab.cx.st)?.ok_or_else(|| anyhow!("no PostgreSQL"))?;
    let c = lab.c(&pg.svc)?;
    let session = |cmds: &[&str]| {
        let mut a = vec!["exec", &c, "psql", "-U", &pg.user, "-d", &pg.db];
        cmds.iter().for_each(|x| a.extend(["-c", x]));
        Command::new("docker").args(&a).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()
    };
    let pid = |of: &str| lab.sql(&format!("SELECT pid FROM pg_stat_activity WHERE state = 'active' AND wait_event = 'PgSleep' AND query LIKE '%{of}%'")).ok().map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
    let listener = session(&["LISTEN eventstore", "SELECT pg_sleep(301)", "SELECT 1"])?;
    let holder = session(&["SELECT pg_advisory_lock(4711), pg_sleep(302)"])?;
    let (Some(listens), Some(holds)) = (lab.until(60, async || pid("pg_sleep(301)")).await, lab.until(60, async || pid("4711), pg_sleep(302)")).await) else { bail!("the two sessions beside the app did not start") };
    let release = async {
        // An append gives up after 20 s.
        let waited = waits_for(lab, 4711, 15).await;
        lab.sql(&format!("SELECT pg_terminate_backend({holds})")).map(|_| waited)
    };
    let (answer, waited) = tokio::join!(lab.post("tasks/add-task", json!({ "title": "locks" })), release);
    f.setup("add-task", &answer);
    f.want(waited?, "an append while advisory lock 4711 is held", "waits for it", "no waiting session");
    let _ = holder.wait_with_output()?;
    lab.sql(&format!("SELECT pg_cancel_backend({listens})"))?;
    let heard = String::from_utf8_lossy(&listener.wait_with_output()?.stdout).to_string();
    f.want(heard.contains("notification \"eventstore\""), "the channel eventstore during an append", "a notification", heard);
    lab.stores_only().await?;
    let c = lab.c(&pg.svc)?;
    let held = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted AND classid = 0 AND objid = 4712";
    let holder = Command::new("docker").args(["exec", &c, "psql", "-U", &pg.user, "-d", &pg.db, "-c", "SELECT pg_advisory_lock(4712), pg_sleep(300)"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()?;
    if lab.until(60, async || lab.sql(held).ok().filter(|n| n.trim() == "1")).await.is_none() {
        bail!("no session holds advisory lock 4712");
    }
    lab.up(&["api", "worker"]).await?;
    let waited = waits_for(lab, 4712, 60).await;
    let table = lab.sql("SELECT count(*) FROM information_schema.tables WHERE table_name = 'eventstore'")?;
    f.want(waited, "a start on an empty database while advisory lock 4712 is held", "waits for it before it makes the schema", "no waiting session");
    f.same("tables named eventstore while the lock is held", "0".to_string(), table.trim().to_string());
    lab.sql("SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND granted AND classid = 0 AND objid = 4712")?;
    let _ = holder.wait_with_output()?;
    lab.ready().await?;
    lab.keep();
    f.done()
}

fn company(name: &str, slug: &str) -> Value {
    json!({ "slug": slug, "name": name, "district": "ML", "branchCodes": ["A", "B"], "listedOn": "2026-03-01" })
}

fn stored_row(lab: &Lab<'_>, id: &str) -> Result<Value> {
    Ok(lab.docs("rm_companies", json!({ "$or": [{ "_id": id }, { "id": id }] }))?.into_iter().next().unwrap_or(Value::Null))
}

// blueprint-test: P1001-2.array-field-is-a-native-list
pub async fn native_list(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let a = lab.post("listing/list-company", company("Liste", &lab.tag())).await;
    if f.setup("list-company", &a) {
        lab.row("listing/find-companies", &a.id(), 60).await;
        let e = lab.events_of("listed", &a.id()).await?;
        f.eq("branchCodes in the stored event", json!(["A", "B"]), &e.first().map(|e| e.payload["branchCodes"].clone()).unwrap_or(Value::Null));
        f.eq("branchCodes in app.rm_companies", json!(["A", "B"]), &crate::client::camel_keys(&stored_row(lab, &a.id())?)["branchCodes"]);
    }
    f.done()
}

// blueprint-test: P1001-2.update-takes-the-field-from-the-event
pub async fn update_takes_the_field(lab: &Lab<'_>) -> Result<Outcome> {
    lab.shared().await?;
    let mut f = Found::default();
    let a = lab.post("listing/list-company", company("Alt", &lab.tag())).await;
    if !f.setup("list-company", &a) {
        return f.done();
    }
    let Some(mut before) = lab.row("listing/find-companies", &a.id(), 60).await else {
        f.want(false, "the list", "a row of the listed company", "none within 60 s");
        return f.done();
    };
    f.setup("rename-company", &lab.post("listing/rename-company", json!({ "id": a.id(), "name": "Neu" })).await);
    let after = lab.until(60, async || lab.row("listing/find-companies", &a.id(), 1).await.filter(|r| r["name"] == "Neu")).await;
    before["name"] = json!("Neu");
    f.eq("the row after the rename", before, &after.unwrap_or_else(|| stored_row(lab, &a.id()).unwrap_or(Value::Null)));
    f.done()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_literals_are_read() {
        assert_eq!(seconds(&json!("2m0s")), Some(120.0));
        assert_eq!(seconds(&json!("500ms")), Some(0.5));
        assert_eq!(seconds(&Value::Null), None);
        assert_eq!(literal("  PSP_API_KEY: ${PSP_API_KEY:-}", "PSP_API_KEY"), None);
        assert_eq!(literal("PSP_API_KEY=", "PSP_API_KEY"), None);
        assert_eq!(literal("PSP_API_KEY=abc", "PSP_API_KEY"), Some("abc"));
        assert_eq!(literal("\"env\": \"PSP_API_KEY\",", "PSP_API_KEY"), None);
    }
}
